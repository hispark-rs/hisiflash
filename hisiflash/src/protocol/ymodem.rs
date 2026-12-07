//! YMODEM-1K file transfer protocol implementation.
//!
//! This module implements the YMODEM-1K protocol for file transfer,
//! which is used by HiSilicon boot loaders for firmware transfer. The sender
//! can optionally use the boot loader's 2/4/8 KiB data-packet extensions; the
//! streaming receiver intentionally remains YMODEM-1K compatible.
//!
//! ## Protocol Overview
//!
//! YMODEM-1K uses 1024-byte data blocks with CRC16 error detection:
//!
//! ```text
//! Block format:
//! +-----+-----+------+---------------+--------+
//! | STX | SEQ | ~SEQ |   DATA (1024) | CRC16  |
//! +-----+-----+------+---------------+--------+
//! | 1   | 1   | 1    |     1024      | 2      |
//! +-----+-----+------+---------------+--------+
//! ```

use {
    crate::{
        CancelContext,
        error::{Error, Result},
        protocol::crc::crc16_xmodem,
    },
    log::{debug, trace},
    std::{
        collections::VecDeque,
        io::{Read, Write},
        time::{Duration, Instant},
    },
};

/// YMODEM control characters.
pub mod control {
    /// Start of Header (128-byte block).
    pub const SOH: u8 = 0x01;
    /// Start of Text (1024-byte block).
    pub const STX: u8 = 0x02;
    /// End of Transmission.
    pub const EOT: u8 = 0x04;
    /// Acknowledge.
    pub const ACK: u8 = 0x06;
    /// Not Acknowledge.
    pub const NAK: u8 = 0x15;
    /// Cancel.
    pub const CAN: u8 = 0x18;
    /// CRC mode request character.
    pub const C: u8 = b'C';
}

/// Block size for SOH packets.
pub const SOH_BLOCK_SIZE: usize = 128;

/// Block size for STX packets (YMODEM-1K).
pub const STX_BLOCK_SIZE: usize = 1024;

const DATA_2K: u8 = 0x0A;
const DATA_4K: u8 = 0x0B;
const DATA_8K: u8 = 0x0C;

/// Grace period before treating a standalone 'C' as a retransmission request.
///
/// fbb_burntool does not immediately resend a data block when it sees a lone
/// 'C'. It keeps waiting briefly for an ACK first, which avoids spuriously
/// resending when the boot ROM emits repeated readiness characters while still
/// processing the current block.
const RETRY_REQUEST_GRACE: Duration = Duration::from_millis(300);
const SEBOOT_MAGIC: [u8; 4] = [0xEF, 0xBE, 0xAD, 0xDE];

/// BurnTool waits noticeably longer for the post-EOT 'C' before concluding the
/// session should end without a finish block.
const POST_EOT_C_TIMEOUT: Duration = Duration::from_millis(2500);

/// YMODEM configuration options.
#[derive(Debug, Clone)]
pub struct YmodemConfig {
    /// Timeout for waiting for a character.
    pub char_timeout: Duration,
    /// Timeout for waiting for 'C' character.
    pub c_timeout: Duration,
    /// Maximum retries for sending a block.
    pub max_retries: u32,
    /// Whether to send the finish block even if EOT is ACKed without a trailing
    /// 'C' request.
    pub finish_without_c: bool,
    /// Verbose output level.
    pub verbose: u8,
}

impl Default for YmodemConfig {
    fn default() -> Self {
        Self {
            char_timeout: Duration::from_secs(1),
            c_timeout: Duration::from_secs(60),
            max_retries: 10,
            finish_without_c: true,
            verbose: 0,
        }
    }
}

/// Configuration for a YMODEM-1K receive session.
#[derive(Debug, Clone)]
pub struct YmodemReceiveConfig {
    /// Maximum time to wait for one protocol packet after requesting it.
    pub packet_timeout: Duration,
    /// Maximum number of attempts for each protocol stage.
    pub max_retries: u32,
}

impl Default for YmodemReceiveConfig {
    fn default() -> Self {
        Self {
            packet_timeout: Duration::from_secs(1),
            max_retries: 10,
        }
    }
}

#[derive(Debug)]
struct ReceivedBlock {
    marker: u8,
    sequence: u8,
    data: Vec<u8>,
}

#[derive(Debug)]
enum ReceivedPacket {
    Block(ReceivedBlock),
    Eot,
}

/// Streaming YMODEM-1K receiver.
///
/// The receiver writes accepted payload bytes directly into a caller-provided
/// [`Write`] implementation, so large flash reads do not need an equally large
/// in-memory buffer. The requested byte count is authoritative: padding from
/// the final 1 KiB block is validated but not written.
pub struct YmodemReceiver<'a, P: Read + Write> {
    port: &'a mut P,
    config: YmodemReceiveConfig,
    cancel: &'a CancelContext,
    buffered_input: VecDeque<u8>,
}

impl<'a, P: Read + Write> YmodemReceiver<'a, P> {
    /// Create a receiver with the default configuration.
    pub fn new(port: &'a mut P, cancel: &'a CancelContext) -> Self {
        Self::with_config(port, YmodemReceiveConfig::default(), cancel)
    }

    /// Create a receiver with an explicit configuration.
    pub fn with_config(
        port: &'a mut P,
        config: YmodemReceiveConfig,
        cancel: &'a CancelContext,
    ) -> Self {
        Self {
            port,
            config,
            cancel,
            buffered_input: VecDeque::new(),
        }
    }

    /// Seed the receiver with bytes already read by the preceding SEBOOT stage.
    #[must_use]
    pub fn with_prefetched_input(mut self, input: Vec<u8>) -> Self {
        self.buffered_input = input.into();
        self
    }

    fn attempts(&self) -> u32 {
        self.config
            .max_retries
            .max(1)
    }

    fn check_interrupted(&self) -> Result<()> {
        self.cancel
            .check()
    }

    fn send_control(&mut self, control: &[u8]) -> Result<()> {
        self.check_interrupted()?;
        self.port
            .write_all(control)?;
        self.port
            .flush()?;
        Ok(())
    }

    fn abort_best_effort(&mut self) {
        let _ = self
            .port
            .write_all(&[control::CAN, control::CAN]);
        let _ = self
            .port
            .flush();
    }

    fn read_byte_until(&mut self, deadline: Instant) -> Result<u8> {
        loop {
            self.check_interrupted()?;

            if let Some(byte) = self
                .buffered_input
                .pop_front()
            {
                return Ok(byte);
            }

            if Instant::now() >= deadline {
                return Err(Error::Timeout("Timeout waiting for YMODEM packet".into()));
            }

            let mut buf = [0u8; 4096];
            match self
                .port
                .read(&mut buf)
            {
                Ok(0) => {},
                Ok(n) => {
                    self.buffered_input
                        .extend(&buf[..n]);
                },
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) => {},
                Err(err) => return Err(Error::Io(err)),
            }
        }
    }

    fn read_exact_until(&mut self, output: &mut [u8], deadline: Instant) -> Result<()> {
        let mut offset = 0;
        while offset < output.len() {
            self.check_interrupted()?;

            while offset < output.len() {
                let Some(byte) = self
                    .buffered_input
                    .pop_front()
                else {
                    break;
                };
                output[offset] = byte;
                offset += 1;
            }
            if offset == output.len() {
                return Ok(());
            }

            if Instant::now() >= deadline {
                return Err(Error::Timeout(
                    "Timeout while receiving a YMODEM packet".into(),
                ));
            }

            match self
                .port
                .read(&mut output[offset..])
            {
                Ok(0) => {},
                Ok(n) => offset += n,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) => {},
                Err(err) => return Err(Error::Io(err)),
            }
        }
        Ok(())
    }

    fn receive_packet(&mut self) -> Result<ReceivedPacket> {
        let deadline = Instant::now()
            + self
                .config
                .packet_timeout;

        loop {
            let marker = self.read_byte_until(deadline)?;
            match marker {
                control::SOH | control::STX => {
                    let block_size = if marker == control::SOH {
                        SOH_BLOCK_SIZE
                    } else {
                        STX_BLOCK_SIZE
                    };
                    let mut frame = vec![0u8; 2 + block_size + 2];
                    self.read_exact_until(&mut frame, deadline)?;

                    let sequence = frame[0];
                    let sequence_inverse = frame[1];
                    if sequence_inverse != !sequence {
                        return Err(Error::Protocol(format!(
                            "Invalid YMODEM sequence complement for block {sequence}"
                        )));
                    }

                    let data_end = 2 + block_size;
                    let expected = crc16_xmodem(&frame[2..data_end]);
                    let actual = u16::from_be_bytes([frame[data_end], frame[data_end + 1]]);
                    if expected != actual {
                        return Err(Error::CrcMismatch { expected, actual });
                    }

                    return Ok(ReceivedPacket::Block(ReceivedBlock {
                        marker,
                        sequence,
                        data: frame[2..data_end].to_vec(),
                    }));
                },
                control::EOT => return Ok(ReceivedPacket::Eot),
                control::CAN => {
                    return Err(Error::Ymodem("Transfer cancelled by sender".into()));
                },
                byte => trace!("Ignoring non-YMODEM byte while receiving: {byte:02X}"),
            }
        }
    }

    fn is_retryable(error: &Error) -> bool {
        matches!(
            error,
            Error::Timeout(_) | Error::CrcMismatch { .. } | Error::Protocol(_)
        )
    }

    fn receive_header(&mut self) -> Result<()> {
        let mut last_error = None;
        for attempt in 1..=self.attempts() {
            self.send_control(&[control::C])?;
            match self.receive_packet() {
                Ok(ReceivedPacket::Block(block))
                    if block.marker == control::SOH && block.sequence == 0 =>
                {
                    self.send_control(&[control::ACK, control::C])?;
                    return Ok(());
                },
                Ok(packet) => {
                    last_error = Some(format!("unexpected initial packet: {packet:?}"));
                },
                Err(error) if Self::is_retryable(&error) => {
                    last_error = Some(error.to_string());
                },
                Err(error) => return Err(error),
            }
            debug!("Retrying YMODEM receive header (attempt {attempt})");
        }

        Err(Error::Ymodem(format!(
            "Failed to receive YMODEM header after {} attempts{}",
            self.attempts(),
            last_error
                .map(|error| format!(": {error}"))
                .unwrap_or_default()
        )))
    }

    fn receive_data_block(&mut self, expected_sequence: u8) -> Result<ReceivedBlock> {
        let mut last_error = None;
        for attempt in 1..=self.attempts() {
            match self.receive_packet() {
                Ok(ReceivedPacket::Block(block))
                    if block.marker == control::STX && block.sequence == expected_sequence =>
                {
                    return Ok(block);
                },
                Ok(ReceivedPacket::Block(block))
                    if block.marker == control::STX
                        && block.sequence == expected_sequence.wrapping_sub(1) =>
                {
                    // The sender did not observe our previous ACK. ACK the
                    // duplicate again, but never write its payload twice.
                    self.send_control(&[control::ACK])?;
                    last_error = Some(format!("duplicate YMODEM block {}", block.sequence));
                    continue;
                },
                Ok(ReceivedPacket::Eot) => {
                    return Err(Error::Ymodem(format!(
                        "Received EOT before block {expected_sequence}"
                    )));
                },
                Ok(packet) => {
                    last_error = Some(format!(
                        "unexpected packet while waiting for block {expected_sequence}: {packet:?}"
                    ));
                },
                Err(error) if Self::is_retryable(&error) => {
                    last_error = Some(error.to_string());
                },
                Err(error) => return Err(error),
            }

            self.send_control(&[control::C])?;
            debug!("Requesting YMODEM block {expected_sequence} again (attempt {attempt})");
        }

        Err(Error::Ymodem(format!(
            "Failed to receive YMODEM block {expected_sequence} after {} attempts{}",
            self.attempts(),
            last_error
                .map(|error| format!(": {error}"))
                .unwrap_or_default()
        )))
    }

    fn receive_eot(&mut self, final_sequence: u8) -> Result<()> {
        let mut last_error = None;
        for attempt in 1..=self.attempts() {
            match self.receive_packet() {
                Ok(ReceivedPacket::Eot) => {
                    self.send_control(&[control::ACK, control::C])?;
                    return Ok(());
                },
                Ok(ReceivedPacket::Block(block))
                    if block.marker == control::STX && block.sequence == final_sequence =>
                {
                    // A lost ACK can make the sender repeat the final data block.
                    self.send_control(&[control::ACK])?;
                    last_error = Some(format!("duplicate final YMODEM block {}", block.sequence));
                    continue;
                },
                Ok(packet) => {
                    last_error = Some(format!("unexpected packet before EOT: {packet:?}"));
                },
                Err(error) if Self::is_retryable(&error) => {
                    last_error = Some(error.to_string());
                },
                Err(error) => return Err(error),
            }

            self.send_control(&[control::C])?;
            debug!("Waiting for YMODEM EOT again (attempt {attempt})");
        }

        Err(Error::Ymodem(format!(
            "Failed to receive YMODEM EOT after {} attempts{}",
            self.attempts(),
            last_error
                .map(|error| format!(": {error}"))
                .unwrap_or_default()
        )))
    }

    fn receive_finish(&mut self) -> Result<()> {
        let mut last_error = None;
        for attempt in 1..=self.attempts() {
            match self.receive_packet() {
                Ok(ReceivedPacket::Block(block))
                    if block.marker == control::SOH && block.sequence == 0 =>
                {
                    self.send_control(&[control::ACK])?;
                    return Ok(());
                },
                Ok(ReceivedPacket::Eot) => {
                    // ACK a repeated EOT and renew the request for the final
                    // empty block 0.
                    self.send_control(&[control::ACK, control::C])?;
                    last_error = Some("duplicate EOT".into());
                    continue;
                },
                Ok(packet) => {
                    last_error = Some(format!("unexpected finish packet: {packet:?}"));
                },
                Err(error) if Self::is_retryable(&error) => {
                    last_error = Some(error.to_string());
                },
                Err(error) => return Err(error),
            }

            self.send_control(&[control::C])?;
            debug!("Requesting YMODEM finish block again (attempt {attempt})");
        }

        Err(Error::Ymodem(format!(
            "Failed to receive YMODEM finish block after {} attempts{}",
            self.attempts(),
            last_error
                .map(|error| format!(": {error}"))
                .unwrap_or_default()
        )))
    }

    fn receive_inner<W, F>(
        &mut self,
        expected_size: usize,
        output: &mut W,
        mut progress: F,
    ) -> Result<()>
    where
        W: Write + ?Sized,
        F: FnMut(usize, usize),
    {
        self.receive_header()?;

        let mut received = 0usize;
        let mut expected_sequence = 1u8;
        while received < expected_size {
            self.check_interrupted()?;
            let block = self.receive_data_block(expected_sequence)?;
            let write_size = (expected_size - received).min(
                block
                    .data
                    .len(),
            );
            output.write_all(&block.data[..write_size])?;
            self.send_control(&[control::ACK])?;

            received += write_size;
            progress(received, expected_size);
            expected_sequence = expected_sequence.wrapping_add(1);
        }

        self.receive_eot(expected_sequence.wrapping_sub(1))?;
        self.receive_finish()?;
        Ok(())
    }

    /// Receive exactly `expected_size` payload bytes into `output`.
    ///
    /// On cancellation or an unrecoverable protocol error, the receiver sends
    /// two `CAN` bytes on a best-effort basis and returns the original error.
    pub fn receive<W, F>(&mut self, expected_size: usize, output: &mut W, progress: F) -> Result<()>
    where
        W: Write + ?Sized,
        F: FnMut(usize, usize),
    {
        if expected_size == 0 {
            return Err(Error::Ymodem(
                "YMODEM receive size must be greater than zero".into(),
            ));
        }

        let result = self.receive_inner(expected_size, output, progress);
        if result.is_err() {
            self.abort_best_effort();
        }
        result
    }
}

/// YMODEM transfer handler.
pub struct YmodemTransfer<'a, P: Read + Write> {
    port: &'a mut P,
    config: YmodemConfig,
    cancel: &'a CancelContext,
    packet_size: usize,
    prefetched_input: Vec<u8>,
    trailing_data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlResponse {
    Ack,
    Nak,
    Cancel,
    RetryRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EotOutcome {
    SendFinish,
    Complete,
}

impl<'a, P: Read + Write> YmodemTransfer<'a, P> {
    fn check_interrupted(&self) -> Result<()> {
        self.cancel
            .check()
    }

    /// Create a new YMODEM transfer handler.
    pub fn new(port: &'a mut P, cancel: &'a CancelContext) -> Self {
        Self {
            port,
            config: YmodemConfig::default(),
            cancel,
            packet_size: STX_BLOCK_SIZE,
            prefetched_input: Vec::new(),
            trailing_data: Vec::new(),
        }
    }

    /// Create a new YMODEM transfer handler with custom configuration.
    pub fn with_config(port: &'a mut P, config: YmodemConfig, cancel: &'a CancelContext) -> Self {
        Self {
            port,
            config,
            cancel,
            packet_size: STX_BLOCK_SIZE,
            prefetched_input: Vec::new(),
            trailing_data: Vec::new(),
        }
    }

    /// Configure the data packet size used by this transfer.
    ///
    /// Supported packet sizes are 1024, 2048, 4096, and 8192 bytes. File
    /// information and finish blocks always remain 128-byte SOH packets.
    pub fn with_packet_size(mut self, packet_size: usize) -> Result<Self> {
        Self::data_marker(packet_size)?;
        self.packet_size = packet_size;
        Ok(self)
    }

    /// Seed the transfer with bytes that were already read by a previous stage.
    #[must_use]
    pub fn with_prefetched_input(mut self, prefetched_input: Vec<u8>) -> Self {
        self.prefetched_input = prefetched_input;
        self
    }

    /// Return bytes that were already received while the session was
    /// transitioning out of YMODEM.
    pub fn take_trailing_data(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.trailing_data)
    }

    fn extend_trailing_data(&mut self, data: &[u8], debug_message: &str) {
        if data.is_empty() {
            return;
        }

        let had_magic = self
            .trailing_data
            .windows(SEBOOT_MAGIC.len())
            .any(|window| window == SEBOOT_MAGIC);
        self.trailing_data
            .extend_from_slice(data);

        if !had_magic
            && self
                .trailing_data
                .windows(SEBOOT_MAGIC.len())
                .any(|window| window == SEBOOT_MAGIC)
        {
            debug!("{debug_message}");
        }
    }

    fn read_input(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self
            .prefetched_input
            .is_empty()
        {
            return self
                .port
                .read(buf);
        }

        let n = buf
            .len()
            .min(
                self.prefetched_input
                    .len(),
            );
        buf[..n].copy_from_slice(&self.prefetched_input[..n]);
        self.prefetched_input
            .drain(..n);
        Ok(n)
    }

    fn read_control_response(
        &mut self,
        timeout: Duration,
        retry_request_grace: Option<Duration>,
    ) -> Result<ControlResponse> {
        let start = Instant::now();
        let mut buf = [0u8; 64];
        let mut saw_retry_request = false;
        let mut retry_seen_at: Option<Instant> = None;

        while start.elapsed() < timeout {
            self.check_interrupted()?;

            if let (Some(grace), Some(first_seen_at)) = (retry_request_grace, retry_seen_at)
                && first_seen_at.elapsed() >= grace
            {
                return Ok(ControlResponse::RetryRequested);
            }

            match self.read_input(&mut buf) {
                Ok(0) => {},
                Ok(n) => {
                    let chunk = &buf[..n];

                    if chunk.contains(&control::ACK) {
                        return Ok(ControlResponse::Ack);
                    }
                    if chunk.contains(&control::NAK) {
                        return Ok(ControlResponse::Nak);
                    }
                    if chunk.contains(&control::CAN) {
                        return Ok(ControlResponse::Cancel);
                    }
                    if let Some(grace) = retry_request_grace
                        && chunk
                            .iter()
                            .all(|&byte| byte == control::C)
                    {
                        if grace.is_zero() {
                            return Ok(ControlResponse::RetryRequested);
                        }

                        saw_retry_request = true;
                        retry_seen_at.get_or_insert_with(Instant::now);
                        continue;
                    }

                    trace!("Ignoring non-control YMODEM response bytes: {chunk:02X?}");
                },
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {},
                Err(e) => return Err(Error::Io(e)),
            }
        }

        if retry_request_grace.is_some() && saw_retry_request {
            return Ok(ControlResponse::RetryRequested);
        }

        Err(Error::Timeout("Timeout waiting for YMODEM response".into()))
    }

    fn add_transfer_context(err: Error, context: impl Into<String>) -> Error {
        let context = context.into();
        match err {
            Error::Ymodem(message) => Error::Ymodem(format!("{context}: {message}")),
            Error::Timeout(message) => Error::Ymodem(format!("{context}: timeout: {message}")),
            other => other,
        }
    }

    /// Wait for the receiver to send 'C' (CRC mode request).
    pub fn wait_for_c(&mut self) -> Result<()> {
        debug!("Waiting for 'C' from receiver...");
        let start = Instant::now();

        let mut buf = [0u8; 64];

        while start.elapsed()
            < self
                .config
                .c_timeout
        {
            self.check_interrupted()?;

            match self.read_input(&mut buf) {
                Ok(0) => {},
                Ok(n) => {
                    let chunk = &buf[..n];
                    if chunk.contains(&control::C) {
                        debug!("Received 'C', starting transfer");
                        return Ok(());
                    }

                    trace!("Ignoring bytes while waiting for 'C': {chunk:02X?}");
                },
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {},
                Err(e) => return Err(Error::Io(e)),
            }
        }

        Err(Error::Timeout("Timeout waiting for 'C'".into()))
    }

    fn build_sized_block(seq: u8, data: &[u8], header: u8, block_size: usize) -> Vec<u8> {
        let mut block = Vec::with_capacity(3 + block_size + 2);

        // Header
        block.push(header);
        block.push(seq);
        block.push(!seq);

        // Data (padded with 0x00 if necessary)
        if data.len() >= block_size {
            block.extend_from_slice(&data[..block_size]);
        } else {
            block.extend_from_slice(data);
            block.resize(3 + block_size, 0x00);
        }

        // CRC16
        let crc = crc16_xmodem(&block[3..3 + block_size]);
        block.push((crc >> 8) as u8);
        block.push((crc & 0xFF) as u8);

        block
    }

    /// Build a standard YMODEM block.
    fn build_block(seq: u8, data: &[u8], use_stx: bool) -> Vec<u8> {
        if use_stx {
            Self::build_sized_block(seq, data, control::STX, STX_BLOCK_SIZE)
        } else {
            Self::build_sized_block(seq, data, control::SOH, SOH_BLOCK_SIZE)
        }
    }

    fn data_marker(packet_size: usize) -> Result<u8> {
        match packet_size {
            STX_BLOCK_SIZE => Ok(control::STX),
            2048 => Ok(DATA_2K),
            4096 => Ok(DATA_4K),
            8192 => Ok(DATA_8K),
            _ => Err(Error::Config(format!(
                "Unsupported YMODEM packet size {packet_size}; expected 1024, 2048, 4096, or 8192 bytes"
            ))),
        }
    }

    fn build_data_block(seq: u8, data: &[u8], packet_size: usize) -> Result<Vec<u8>> {
        let marker = Self::data_marker(packet_size)?;
        Ok(Self::build_sized_block(seq, data, marker, packet_size))
    }

    /// Send a block and wait for ACK.
    fn send_block(&mut self, block: &[u8]) -> Result<()> {
        for retry in 0..self
            .config
            .max_retries
        {
            self.check_interrupted()?;
            trace!("Sending block (attempt {})", retry + 1);

            self.port
                .write_all(block)?;
            self.port
                .flush()?;

            match self.read_control_response(
                self.config
                    .char_timeout,
                Some(RETRY_REQUEST_GRACE),
            ) {
                Ok(ControlResponse::Ack) => {
                    trace!("Block ACKed");
                    return Ok(());
                },
                Ok(ControlResponse::Nak) => {
                    debug!("Block NAKed, retrying...");
                },
                Ok(ControlResponse::RetryRequested) => {
                    debug!("Receiver requested block retransmission with 'C'");
                },
                Ok(ControlResponse::Cancel) => {
                    return Err(Error::Ymodem("Transfer cancelled by receiver".into()));
                },
                Err(Error::Timeout(_)) => {
                    debug!("Timeout waiting for ACK, retrying...");
                },
                Err(e) => return Err(e),
            }
        }

        Err(Error::Ymodem(format!(
            "Block transfer failed after {} retries",
            self.config
                .max_retries
        )))
    }

    /// Send file information block (block 0).
    ///
    /// Format: `filename\0filesize\0`
    pub fn send_file_info(&mut self, filename: &str, filesize: usize) -> Result<()> {
        debug!("Sending file info: {filename} ({filesize} bytes)");

        // Build block 0 data
        let mut data = Vec::with_capacity(SOH_BLOCK_SIZE);
        data.extend_from_slice(filename.as_bytes());
        data.push(0x00);
        data.extend_from_slice(
            filesize
                .to_string()
                .as_bytes(),
        );
        data.push(0x00);

        let block = Self::build_block(0, &data, false);
        self.send_block(&block)
            .map_err(|err| {
                Self::add_transfer_context(
                    err,
                    format!("while sending YMODEM file info for {filename}"),
                )
            })
    }

    /// Send EOT (End of Transmission).
    fn send_eot(&mut self) -> Result<EotOutcome> {
        debug!("Sending EOT");

        for _retry in 0..self
            .config
            .max_retries
        {
            self.check_interrupted()?;

            self.port
                .write_all(&[control::EOT])?;
            self.port
                .flush()?;

            let response_deadline = Instant::now()
                + if self
                    .config
                    .finish_without_c
                {
                    self.config
                        .char_timeout
                } else {
                    self.config
                        .char_timeout
                        .max(POST_EOT_C_TIMEOUT)
                };
            let mut saw_ack = false;
            let mut ack_seen_at: Option<Instant> = None;
            let mut transition_data = Vec::new();
            let mut buf = [0u8; 64];

            loop {
                self.check_interrupted()?;

                if self
                    .config
                    .finish_without_c
                    && let Some(ack_time) = ack_seen_at
                    && ack_time.elapsed() >= Duration::from_millis(300)
                {
                    debug!("EOT ACKed without trailing 'C'");
                    return Ok(EotOutcome::Complete);
                }

                let now = Instant::now();
                if now >= response_deadline {
                    break;
                }

                match self.read_input(&mut buf) {
                    Ok(0) => {},
                    Ok(n) => {
                        let chunk = &buf[..n];
                        let saw_c = chunk.contains(&control::C);
                        let saw_ack_in_chunk = chunk.contains(&control::ACK);

                        if chunk.contains(&control::CAN) {
                            return Err(Error::Ymodem("Transfer cancelled by receiver".into()));
                        }
                        if chunk.contains(&control::NAK) {
                            break;
                        }
                        if saw_c && (saw_ack || saw_ack_in_chunk) {
                            return Ok(EotOutcome::SendFinish);
                        }
                        if saw_ack_in_chunk {
                            saw_ack = true;
                            ack_seen_at = Some(Instant::now());
                        }

                        if !chunk
                            .iter()
                            .all(|&byte| {
                                matches!(
                                    byte,
                                    control::ACK | control::NAK | control::CAN | control::C
                                )
                            })
                        {
                            transition_data.extend_from_slice(chunk);
                            if transition_data
                                .windows(SEBOOT_MAGIC.len())
                                .any(|window| window == SEBOOT_MAGIC)
                            {
                                self.extend_trailing_data(
                                    &transition_data,
                                    "EOT followed by SEBOOT response; handing trailing bytes to caller",
                                );
                                return Ok(EotOutcome::Complete);
                            }

                            trace!("Ignoring non-control YMODEM response bytes: {chunk:02X?}");
                        }
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                        if saw_ack
                            && self
                                .config
                                .finish_without_c
                        {
                            debug!("EOT ACKed without trailing 'C'");
                            return Ok(EotOutcome::Complete);
                        }
                    },
                    Err(e) => return Err(Error::Io(e)),
                }
            }

            if saw_ack {
                self.extend_trailing_data(&transition_data, "EOT buffered trailing response bytes");
                debug!("EOT ACKed without trailing 'C'");
                return Ok(EotOutcome::Complete);
            }
        }

        // Consider EOT sent even without ACK
        Ok(EotOutcome::Complete)
    }

    /// Send finish block (empty block 0 to end session).
    pub fn send_finish(&mut self) -> Result<()> {
        debug!("Sending finish block");
        let block = Self::build_block(0, &[], false);

        for retry in 0..self
            .config
            .max_retries
        {
            self.check_interrupted()?;
            trace!("Sending finish block (attempt {})", retry + 1);

            self.port
                .write_all(&block)?;
            self.port
                .flush()?;

            let start = Instant::now();
            let mut buf = [0u8; 64];
            let mut transition_data = Vec::new();

            while start.elapsed()
                < self
                    .config
                    .char_timeout
            {
                self.check_interrupted()?;

                match self.read_input(&mut buf) {
                    Ok(0) => {},
                    Ok(n) => {
                        let chunk = &buf[..n];

                        if chunk.contains(&control::CAN) {
                            return Err(Error::Ymodem("Transfer cancelled by receiver".into()));
                        }
                        if chunk.contains(&control::NAK) {
                            debug!("Finish block NAKed, retrying...");
                            break;
                        }
                        if let Some(ack_index) = chunk
                            .iter()
                            .position(|&byte| byte == control::ACK)
                        {
                            transition_data.extend_from_slice(&chunk[..ack_index]);
                            transition_data.extend_from_slice(&chunk[ack_index + 1..]);
                            self.extend_trailing_data(
                                &transition_data,
                                "Finish block ACK followed by SEBOOT response; handing trailing bytes to caller",
                            );
                            trace!("Finish block ACKed");
                            return Ok(());
                        }

                        transition_data.extend_from_slice(chunk);
                        trace!(
                            "Ignoring non-control YMODEM response bytes after finish block: {chunk:02X?}"
                        );
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {},
                    Err(e) => return Err(Error::Io(e)),
                }
            }

            debug!("Timeout waiting for finish block ACK, retrying...");
        }

        Err(Error::Ymodem(format!(
            "Block transfer failed after {} retries",
            self.config
                .max_retries
        )))
    }

    /// Transfer file data.
    ///
    /// # Arguments
    ///
    /// * `filename` - Name of the file being transferred
    /// * `data` - File data to transfer
    /// * `progress` - Optional progress callback (current, total)
    pub fn transfer<F>(&mut self, filename: &str, data: &[u8], mut progress: F) -> Result<()>
    where
        F: FnMut(usize, usize),
    {
        self.check_interrupted()?;

        debug!(
            "Starting YMODEM transfer: {} ({} bytes)",
            filename,
            data.len()
        );

        // Wait for receiver to request transfer
        self.wait_for_c()
            .map_err(|err| {
                Self::add_transfer_context(
                    err,
                    format!("while waiting for receiver request for {filename}"),
                )
            })?;

        // Send file info (block 0)
        self.send_file_info(filename, data.len())?;

        // Note: WS63 device does NOT send a second 'C' after block 0 ACK.
        // Proceed directly to data blocks (confirmed by fbb_burntool and ws63flash).

        // Send data blocks
        let mut seq: u8 = 1;
        let mut offset = 0;
        let total = data.len();

        while offset < total {
            self.check_interrupted()?;

            let chunk_end = offset
                .saturating_add(self.packet_size)
                .min(total);
            let chunk = &data[offset..chunk_end];

            let block = Self::build_data_block(seq, chunk, self.packet_size)?;
            self.send_block(&block)
                .map_err(|err| {
                    Self::add_transfer_context(
                        err,
                        format!(
                            "while sending YMODEM data block {seq} for {filename} at offset 0x{offset:08X}"
                        ),
                    )
                })?;

            offset = chunk_end;
            seq = seq.wrapping_add(1);

            progress(offset, total);
        }

        // Send EOT
        let eot_outcome = self
            .send_eot()
            .map_err(|err| {
                Self::add_transfer_context(
                    err,
                    format!("while finishing YMODEM payload for {filename}"),
                )
            })?;

        if matches!(eot_outcome, EotOutcome::SendFinish)
            || self
                .config
                .finish_without_c
        {
            let _ = self
                .send_finish()
                .map_err(|err| {
                    Self::add_transfer_context(
                        err,
                        format!("while closing YMODEM session for {filename}"),
                    )
                });
        }

        debug!("YMODEM transfer complete");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_block_soh() {
        let data = [0x01, 0x02, 0x03];

        let block = YmodemTransfer::<std::io::Cursor<Vec<u8>>>::build_block(1, &data, false);

        assert_eq!(block[0], control::SOH);
        assert_eq!(block[1], 1);
        assert_eq!(block[2], 0xFE);
        assert_eq!(block.len(), 3 + SOH_BLOCK_SIZE + 2);
    }

    #[test]
    fn test_build_block_stx() {
        let data = vec![0xAA; STX_BLOCK_SIZE];

        let block = YmodemTransfer::<std::io::Cursor<Vec<u8>>>::build_block(5, &data, true);

        assert_eq!(block[0], control::STX);
        assert_eq!(block[1], 5);
        assert_eq!(block[2], 0xFA);
        assert_eq!(block.len(), 3 + STX_BLOCK_SIZE + 2);
    }

    // =====================================================================
    // Regression tests for YMODEM protocol fixes
    // =====================================================================

    /// Mock serial port with separate read/write buffers for YMODEM testing.
    ///
    /// Unlike `Cursor<Vec<u8>>`, this keeps reads and writes independent.
    struct MockSerial {
        read_chunks: std::collections::VecDeque<Vec<u8>>,
        write_buf: Vec<u8>,
    }

    impl MockSerial {
        fn new(response: &[u8]) -> Self {
            let chunks = response
                .iter()
                .copied()
                .map(|byte| vec![byte])
                .collect::<Vec<_>>();
            Self::with_chunks(chunks)
        }

        fn with_chunks<I>(chunks: I) -> Self
        where
            I: IntoIterator<Item = Vec<u8>>,
        {
            Self {
                read_chunks: chunks
                    .into_iter()
                    .collect(),
                write_buf: Vec::new(),
            }
        }
    }

    impl std::io::Read for MockSerial {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self
                .read_chunks
                .is_empty()
            {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no data"));
            }

            let chunk = self
                .read_chunks
                .pop_front()
                .unwrap();
            let n = buf
                .len()
                .min(chunk.len());
            buf[..n].copy_from_slice(&chunk[..n]);

            if n < chunk.len() {
                self.read_chunks
                    .push_front(chunk[n..].to_vec());
            }

            Ok(n)
        }
    }

    impl std::io::Write for MockSerial {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.write_buf
                .extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct FailingWriter;

    impl std::io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("output failed"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Regression: YMODEM transfer must only call wait_for_c ONCE at the start.
    ///
    /// WS63 device sends a single 'C' after acknowledging the download command
    /// (or after handshake for LoaderBoot). It does NOT send a second 'C' after
    /// block 0 (file info) ACK. Previously hisiflash called wait_for_c twice
    /// (once in transfer(), once before data blocks), causing a timeout on the
    /// second wait.
    ///
    /// Reference: ws63flash ymodem_xfer() only waits for 'C' once at the start,
    /// then sends block 0, then immediately proceeds to data blocks.
    /// fbb_burntool HandleWaitStartC also transitions to data sending after
    /// one 'C' received.
    #[test]
    fn test_ymodem_transfer_single_c_wait() {
        // Simulate device that sends: C, ACK(block0), ACK(data), ACK(EOT), ACK(finish)
        // NO second 'C' between block 0 ACK and data blocks.
        let response = vec![
            control::C,   // Initial 'C' for YMODEM start
            control::ACK, // ACK for block 0 (file info)
            control::ACK, // ACK for data block 1
            control::ACK, // ACK for EOT
            control::ACK, // ACK for finish block
        ];

        let mut port = MockSerial::new(&response);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 1,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let test_data = vec![0x42; 100]; // Small test payload
        let result = ymodem.transfer("test.bin", &test_data, |_, _| {});

        assert!(
            result.is_ok(),
            "YMODEM transfer should succeed with single 'C' (no second 'C' after block 0). Error: \
             {:?}",
            result.err()
        );
    }

    /// Regression: YMODEM transfer must NOT wait for 'C' before finish block.
    ///
    /// After EOT is ACKed, ws63flash sends the finish block immediately.
    /// Previously hisiflash waited for 'C' before send_finish(), which could
    /// timeout if the device doesn't send 'C' at that point.
    #[test]
    fn test_ymodem_no_c_before_finish() {
        // Response sequence without any extra 'C' between EOT ACK and finish
        let response = vec![
            control::C,   // Initial 'C'
            control::ACK, // ACK for block 0
            control::ACK, // ACK for data block 1
            control::ACK, // ACK for EOT
            // Note: NO 'C' here before finish block
            control::ACK, // ACK for finish block
        ];

        let mut port = MockSerial::new(&response);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 1,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let test_data = vec![0x55; 50];
        let result = ymodem.transfer("test.bin", &test_data, |_, _| {});

        assert!(
            result.is_ok(),
            "YMODEM should complete without waiting for 'C' before finish block. Error: {:?}",
            result.err()
        );
    }

    /// Regression: YMODEM transfer with exactly 1024 bytes (one full STX
    /// block).
    #[test]
    fn test_ymodem_transfer_exact_block_size() {
        let response = vec![
            control::C,   // Initial 'C'
            control::ACK, // ACK for block 0
            control::ACK, // ACK for data block 1
            control::ACK, // ACK for EOT
            control::ACK, // ACK for finish block
        ];

        let mut port = MockSerial::new(&response);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 1,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let test_data = vec![0xCC; STX_BLOCK_SIZE]; // Exactly 1024 bytes
        let result = ymodem.transfer("exact_block.bin", &test_data, |_, _| {});

        assert!(
            result.is_ok(),
            "YMODEM should handle exactly 1024-byte payload. Error: {:?}",
            result.err()
        );
    }

    /// Regression: YMODEM transfer with multi-block data.
    #[test]
    fn test_ymodem_transfer_multi_block() {
        let num_blocks = 3;
        let mut response = vec![
            control::C,   // Initial 'C'
            control::ACK, // ACK for block 0
        ];
        response.extend(std::iter::repeat_n(control::ACK, num_blocks)); // ACK for each data block
        response.push(control::ACK); // ACK for EOT
        response.push(control::ACK); // ACK for finish block

        let mut port = MockSerial::new(&response);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 1,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        // 3 full blocks = 3072 bytes
        let test_data = vec![0xDD; STX_BLOCK_SIZE * num_blocks];
        let mut progress_calls = 0;
        let result = ymodem.transfer("multi_block.bin", &test_data, |current, total| {
            assert_eq!(total, STX_BLOCK_SIZE * num_blocks);
            assert!(current <= total);
            progress_calls += 1;
        });

        assert!(
            result.is_ok(),
            "YMODEM should handle multi-block transfer. Error: {:?}",
            result.err()
        );
        assert_eq!(
            progress_calls, num_blocks,
            "Progress should be called once per block"
        );
    }

    fn assert_sender_packet_mode(packet_size: usize, marker: u8, explicit: bool) {
        let response = [
            control::C,
            control::ACK,
            control::ACK,
            control::ACK,
            control::ACK,
            control::C,
            control::ACK,
        ];
        let mut port = MockSerial::new(&response);
        let cancel = crate::CancelContext::none();
        let sender = YmodemTransfer::new(&mut port, &cancel);
        let mut sender = if explicit {
            sender
                .with_packet_size(packet_size)
                .expect("packet size should be supported")
        } else {
            sender
        };
        let payload = (0..=packet_size)
            .map(|index| u8::try_from(index % 251).expect("value is bounded below 251"))
            .collect::<Vec<_>>();
        let mut progress = Vec::new();

        sender
            .transfer("packet-mode.bin", &payload, |current, total| {
                progress.push((current, total));
            })
            .expect("configured transfer should succeed");
        drop(sender);

        let block0_size = 3 + SOH_BLOCK_SIZE + 2;
        let data_frame_size = 3 + packet_size + 2;
        let first = &port.write_buf[block0_size..block0_size + data_frame_size];
        let second =
            &port.write_buf[block0_size + data_frame_size..block0_size + 2 * data_frame_size];
        let eot_offset = block0_size + 2 * data_frame_size;
        let finish_offset = eot_offset + 1;

        assert_eq!(port.write_buf[0], control::SOH);
        assert_eq!(&first[..3], &[marker, 1, 0xFE]);
        assert_eq!(&second[..3], &[marker, 2, 0xFD]);
        assert_eq!(&first[3..3 + packet_size], &payload[..packet_size]);
        assert_eq!(second[3], payload[packet_size]);
        assert!(
            second[4..3 + packet_size]
                .iter()
                .all(|&byte| byte == 0)
        );
        let first_crc = crc16_xmodem(&first[3..3 + packet_size]);
        let second_crc = crc16_xmodem(&second[3..3 + packet_size]);
        assert_eq!(&first[data_frame_size - 2..], &first_crc.to_be_bytes());
        assert_eq!(&second[data_frame_size - 2..], &second_crc.to_be_bytes());
        assert_eq!(port.write_buf[eot_offset], control::EOT);
        assert_eq!(port.write_buf[finish_offset], control::SOH);
        assert_eq!(
            port.write_buf
                .len(),
            finish_offset + 3 + SOH_BLOCK_SIZE + 2
        );
        assert_eq!(
            progress,
            vec![
                (packet_size, packet_size + 1),
                (packet_size + 1, packet_size + 1)
            ]
        );
    }

    #[test]
    fn sender_defaults_to_1k_data_frames() {
        assert_sender_packet_mode(STX_BLOCK_SIZE, control::STX, false);
    }

    #[test]
    fn sender_uses_2k_data_frames_when_configured() {
        assert_sender_packet_mode(2048, DATA_2K, true);
    }

    #[test]
    fn sender_uses_4k_data_frames_when_configured() {
        assert_sender_packet_mode(4096, DATA_4K, true);
    }

    #[test]
    fn sender_uses_8k_data_frames_when_configured() {
        assert_sender_packet_mode(8192, DATA_8K, true);
    }

    #[test]
    fn sender_packet_size_builder_accepts_only_supported_sizes() {
        for packet_size in [STX_BLOCK_SIZE, 2048, 4096, 8192] {
            let mut port = MockSerial::new(&[]);
            let cancel = crate::CancelContext::none();
            assert!(
                YmodemTransfer::new(&mut port, &cancel)
                    .with_packet_size(packet_size)
                    .is_ok(),
                "{packet_size} should be accepted"
            );
        }

        for packet_size in [
            0,
            1,
            1023,
            1025,
            2047,
            2049,
            4095,
            4097,
            8191,
            8193,
            usize::MAX,
        ] {
            let mut port = MockSerial::new(&[]);
            let cancel = crate::CancelContext::none();
            let result = YmodemTransfer::new(&mut port, &cancel).with_packet_size(packet_size);
            assert!(
                matches!(result, Err(Error::Config(_))),
                "{packet_size} should be rejected"
            );
            assert!(
                port.write_buf
                    .is_empty()
            );
        }
    }

    #[test]
    fn test_ymodem_transfer_accepts_ack_amid_noise() {
        let mut port = MockSerial::with_chunks([
            vec![control::C],
            b"ready for download\r\n\x06".to_vec(),
            b"log noise\x06".to_vec(),
            vec![control::C],
            vec![control::ACK],
        ]);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 2,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let test_data = vec![0xA5; 32];
        let result = ymodem.transfer("noisy.bin", &test_data, |_, _| {});

        assert!(
            result.is_ok(),
            "YMODEM should accept ACK embedded in serial log noise. Error: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_ymodem_skips_finish_without_c_when_configured() {
        let mut port = MockSerial::with_chunks([
            vec![control::C],
            vec![control::ACK],
            vec![control::ACK],
            vec![control::ACK],
        ]);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 1,
            finish_without_c: false,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let test_data = vec![0x5A; 32];
        let result = ymodem.transfer("bs21e.bin", &test_data, |_, _| {});

        assert!(
            result.is_ok(),
            "YMODEM should complete when EOT is ACKed without trailing 'C' and finish block is disabled. Error: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_ymodem_transfer_retries_block_on_c_request() {
        let mut port = MockSerial::with_chunks([
            vec![control::C],
            vec![control::ACK],
            vec![control::C],
            vec![control::ACK],
            vec![control::ACK],
            vec![control::ACK],
        ]);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 2,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let test_data = vec![0x5A; 16];
        let result = ymodem.transfer("retry.bin", &test_data, |_, _| {});

        assert!(
            result.is_ok(),
            "YMODEM should retry the current block when receiver sends 'C'. Error: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_ymodem_handles_ack_and_c_in_same_eot_chunk() {
        let mut port = MockSerial::with_chunks([
            vec![control::C],
            vec![control::ACK],
            vec![control::ACK],
            vec![control::ACK, control::C],
            vec![control::ACK, 0xEF, 0xBE, 0xAD, 0xDE, 0x01],
        ]);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(100),
            c_timeout: Duration::from_millis(200),
            max_retries: 1,
            finish_without_c: false,
            verbose: 0,
        };

        let cancel = crate::CancelContext::none();
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let test_data = vec![0x5A; 32];
        let result = ymodem.transfer("bs21e.bin", &test_data, |_, _| {});
        let trailing_data = ymodem.take_trailing_data();
        drop(ymodem);

        assert!(
            result.is_ok(),
            "YMODEM should send finish block when ACK and 'C' arrive in the same EOT read. Error: {:?}",
            result.err()
        );

        let finish_block = YmodemTransfer::<std::io::Cursor<Vec<u8>>>::build_block(0, &[], false);
        assert!(
            port.write_buf
                .ends_with(&finish_block),
            "finish block should be written after mixed ACK+'C' EOT response"
        );
        assert_eq!(
            trailing_data,
            vec![0xEF, 0xBE, 0xAD, 0xDE, 0x01],
            "trailing SEBOOT bytes after finish ACK should be preserved for the caller"
        );
    }

    #[test]
    fn test_wait_for_c_interrupted_immediate() {
        let mut port = MockSerial::new(&[]);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(50),
            c_timeout: Duration::from_millis(100),
            max_retries: 1,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::new(|| true);
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let result = ymodem.wait_for_c();

        assert!(matches!(
            result,
            Err(Error::Io(ref io)) if io.kind() == std::io::ErrorKind::Interrupted
        ));
    }

    #[test]
    fn test_transfer_interrupted_before_start() {
        let mut port = MockSerial::new(&[]);
        let config = YmodemConfig {
            char_timeout: Duration::from_millis(50),
            c_timeout: Duration::from_millis(100),
            max_retries: 1,
            finish_without_c: true,
            verbose: 0,
        };

        let cancel = crate::CancelContext::new(|| true);
        let mut ymodem = YmodemTransfer::with_config(&mut port, config, &cancel);
        let result = ymodem.transfer("app.bin", &[0x11, 0x22], |_, _| {});

        assert!(matches!(
            result,
            Err(Error::Io(ref io)) if io.kind() == std::io::ErrorKind::Interrupted
        ));
        assert!(
            port.write_buf
                .is_empty(),
            "Interrupted transfer should not write any YMODEM data"
        );
    }

    #[test]
    fn receiver_remains_fixed_to_1k_data_frames() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x001\x00", false);
        let extended_data = YmodemTransfer::<MockSerial>::build_data_block(1, &[0x5A], 2048)
            .expect("2 KiB sender frame should build");
        let mut input = Vec::new();
        input.extend_from_slice(&header);
        input.extend_from_slice(&extended_data);

        let mut port = MockSerial::with_chunks([input]);
        let config = YmodemReceiveConfig {
            packet_timeout: Duration::from_millis(1),
            max_retries: 1,
        };
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::with_config(&mut port, config, &cancel);
        let mut output = Vec::new();

        let result = receiver.receive(1, &mut output, |_, _| {});

        assert!(matches!(result, Err(Error::Ymodem(_))));
        assert!(output.is_empty());
        assert!(
            port.write_buf
                .ends_with(&[control::CAN, control::CAN])
        );
    }

    #[test]
    fn receiver_streams_requested_bytes_and_trims_last_block() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x004\x00", false);
        let payload = [0xDE, 0xAD, 0xBE, 0xEF];
        let data = YmodemTransfer::<MockSerial>::build_block(1, &payload, true);
        let finish = YmodemTransfer::<MockSerial>::build_block(0, &[], false);

        let mut input = Vec::new();
        input.extend_from_slice(&header);
        input.extend_from_slice(&data);
        input.push(control::EOT);
        input.extend_from_slice(&finish);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();
        let mut progress = Vec::new();

        receiver
            .receive(payload.len(), &mut output, |current, total| {
                progress.push((current, total));
            })
            .expect("valid upload should be received");

        assert_eq!(output, payload);
        assert_eq!(progress, [(payload.len(), payload.len())]);
        assert_eq!(
            port.write_buf,
            [
                control::C,
                control::ACK,
                control::C,
                control::ACK,
                control::ACK,
                control::C,
                control::ACK,
            ]
        );
    }

    #[test]
    fn receiver_requests_retransmission_after_bad_crc() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x003\x00", false);
        let payload = [0x11, 0x22, 0x33];
        let good_data = YmodemTransfer::<MockSerial>::build_block(1, &payload, true);
        let mut bad_data = good_data.clone();
        let last = bad_data
            .len()
            .checked_sub(1)
            .unwrap();
        bad_data[last] ^= 0xFF;
        let finish = YmodemTransfer::<MockSerial>::build_block(0, &[], false);

        let mut input = Vec::new();
        input.extend_from_slice(&header);
        input.extend_from_slice(&bad_data);
        input.extend_from_slice(&good_data);
        input.push(control::EOT);
        input.extend_from_slice(&finish);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();

        receiver
            .receive(payload.len(), &mut output, |_, _| {})
            .expect("CRC failure should request and accept a retransmission");

        assert_eq!(output, payload);
        assert_eq!(
            port.write_buf,
            [
                control::C,
                control::ACK,
                control::C,
                control::C,
                control::ACK,
                control::ACK,
                control::C,
                control::ACK,
            ]
        );
    }

    #[test]
    fn receiver_acks_duplicate_block_without_writing_it_twice() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x001025\x00", false);
        let first_payload = vec![0xA5; STX_BLOCK_SIZE];
        let first = YmodemTransfer::<MockSerial>::build_block(1, &first_payload, true);
        let second = YmodemTransfer::<MockSerial>::build_block(2, &[0x5A], true);
        let finish = YmodemTransfer::<MockSerial>::build_block(0, &[], false);

        let mut input = Vec::new();
        input.extend_from_slice(&header);
        input.extend_from_slice(&first);
        input.extend_from_slice(&first);
        input.extend_from_slice(&second);
        input.push(control::EOT);
        input.extend_from_slice(&finish);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();
        let mut progress = Vec::new();

        receiver
            .receive(STX_BLOCK_SIZE + 1, &mut output, |current, total| {
                progress.push((current, total));
            })
            .expect("a duplicate block should be harmless");

        assert_eq!(output.len(), STX_BLOCK_SIZE + 1);
        assert_eq!(&output[..STX_BLOCK_SIZE], first_payload);
        assert_eq!(output[STX_BLOCK_SIZE], 0x5A);
        assert_eq!(
            progress,
            [
                (STX_BLOCK_SIZE, STX_BLOCK_SIZE + 1),
                (STX_BLOCK_SIZE + 1, STX_BLOCK_SIZE + 1),
            ]
        );
        assert_eq!(
            port.write_buf,
            [
                control::C,
                control::ACK,
                control::C,
                control::ACK,
                control::ACK,
                control::ACK,
                control::ACK,
                control::C,
                control::ACK,
            ]
        );
    }

    #[test]
    fn receiver_aborts_wire_session_when_cancelled() {
        let mut port = MockSerial::new(&[]);
        let cancel = crate::CancelContext::new(|| true);
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();

        let result = receiver.receive(1, &mut output, |_, _| {});

        assert!(matches!(
            result,
            Err(Error::Io(ref error)) if error.kind() == std::io::ErrorKind::Interrupted
        ));
        assert!(output.is_empty());
        assert_eq!(port.write_buf, [control::CAN, control::CAN]);
    }

    #[test]
    fn receiver_retries_timed_out_header_then_aborts() {
        let mut port = MockSerial::new(&[]);
        let cancel = crate::CancelContext::none();
        let config = YmodemReceiveConfig {
            packet_timeout: Duration::from_millis(1),
            max_retries: 2,
        };
        let mut receiver = YmodemReceiver::with_config(&mut port, config, &cancel);
        let mut output = Vec::new();

        let result = receiver.receive(1, &mut output, |_, _| {});

        assert!(matches!(result, Err(Error::Ymodem(_))));
        assert!(output.is_empty());
        assert_eq!(
            port.write_buf,
            [control::C, control::C, control::CAN, control::CAN]
        );
    }

    #[test]
    fn receiver_rejects_eot_before_requested_size_is_received() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x001\x00", false);
        let mut input = header;
        input.push(control::EOT);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();

        let result = receiver.receive(1, &mut output, |_, _| {});

        assert!(matches!(result, Err(Error::Ymodem(_))));
        assert!(output.is_empty());
        assert_eq!(
            port.write_buf,
            [
                control::C,
                control::ACK,
                control::C,
                control::CAN,
                control::CAN,
            ]
        );
    }

    #[test]
    fn receiver_requires_final_empty_block() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x001\x00", false);
        let data = YmodemTransfer::<MockSerial>::build_block(1, &[0x7E], true);
        let mut input = Vec::new();
        input.extend_from_slice(&header);
        input.extend_from_slice(&data);
        input.push(control::EOT);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let config = YmodemReceiveConfig {
            packet_timeout: Duration::from_millis(1),
            max_retries: 1,
        };
        let mut receiver = YmodemReceiver::with_config(&mut port, config, &cancel);
        let mut output = Vec::new();

        let result = receiver.receive(1, &mut output, |_, _| {});

        assert!(matches!(result, Err(Error::Ymodem(_))));
        assert_eq!(output, [0x7E]);
        assert_eq!(
            port.write_buf,
            [
                control::C,
                control::ACK,
                control::C,
                control::ACK,
                control::ACK,
                control::C,
                control::C,
                control::CAN,
                control::CAN,
            ]
        );
    }

    #[test]
    fn receiver_preserves_prefetched_bytes_across_single_byte_reads() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x002\x00", false);
        let data = YmodemTransfer::<MockSerial>::build_block(1, &[0xCA, 0xFE], true);
        let finish = YmodemTransfer::<MockSerial>::build_block(0, &[], false);

        let split = 7;
        let prefetched = header[..split].to_vec();
        let mut remaining = header[split..].to_vec();
        remaining.extend_from_slice(&data);
        remaining.push(control::EOT);
        remaining.extend_from_slice(&finish);

        let mut port = MockSerial::new(&remaining);
        let cancel = crate::CancelContext::none();
        let mut receiver =
            YmodemReceiver::new(&mut port, &cancel).with_prefetched_input(prefetched);
        let mut output = Vec::new();

        receiver
            .receive(2, &mut output, |_, _| {})
            .expect("prefetched and fragmented input should form one session");

        assert_eq!(output, [0xCA, 0xFE]);
    }

    #[test]
    fn receiver_wraps_block_sequence_after_255() {
        const BLOCK_COUNT: usize = 256;
        let total = BLOCK_COUNT * STX_BLOCK_SIZE;
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x00262144\x00", false);
        let finish = YmodemTransfer::<MockSerial>::build_block(0, &[], false);

        let mut input = header;
        for index in 0..BLOCK_COUNT {
            let sequence = u8::try_from(index)
                .expect("block index is bounded to one byte")
                .wrapping_add(1);
            let payload = vec![sequence; STX_BLOCK_SIZE];
            let block = YmodemTransfer::<MockSerial>::build_block(sequence, &payload, true);
            input.extend_from_slice(&block);
        }
        input.push(control::EOT);
        input.extend_from_slice(&finish);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();

        receiver
            .receive(total, &mut output, |_, _| {})
            .expect("block sequence 255 must wrap to zero");

        assert_eq!(output.len(), total);
        assert_eq!(output[0], 1);
        assert_eq!(output[254 * STX_BLOCK_SIZE], 255);
        assert_eq!(output[255 * STX_BLOCK_SIZE], 0);
    }

    #[test]
    fn receiver_retries_header_with_bad_crc() {
        let good_header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x001\x00", false);
        let mut bad_header = good_header.clone();
        let last = bad_header
            .len()
            .checked_sub(1)
            .unwrap();
        bad_header[last] ^= 0x01;
        let data = YmodemTransfer::<MockSerial>::build_block(1, &[0x42], true);
        let finish = YmodemTransfer::<MockSerial>::build_block(0, &[], false);

        let mut input = bad_header;
        input.extend_from_slice(&good_header);
        input.extend_from_slice(&data);
        input.push(control::EOT);
        input.extend_from_slice(&finish);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();

        receiver
            .receive(1, &mut output, |_, _| {})
            .expect("a bad header CRC should trigger another C request");

        assert_eq!(output, [0x42]);
        assert_eq!(
            port.write_buf[..2],
            [control::C, control::C],
            "receiver must request the header again"
        );
    }

    #[test]
    fn receiver_propagates_output_error_and_aborts_sender() {
        let header = YmodemTransfer::<MockSerial>::build_block(0, b"dump.bin\x001\x00", false);
        let data = YmodemTransfer::<MockSerial>::build_block(1, &[0x42], true);
        let mut input = header;
        input.extend_from_slice(&data);

        let mut port = MockSerial::with_chunks([input]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = FailingWriter;
        let mut progress_called = false;

        let result = receiver.receive(1, &mut output, |_, _| progress_called = true);

        assert!(matches!(result, Err(Error::Io(_))));
        assert!(!progress_called);
        assert_eq!(
            port.write_buf,
            [
                control::C,
                control::ACK,
                control::C,
                control::CAN,
                control::CAN,
            ]
        );
    }

    #[test]
    fn receiver_rejects_zero_length_without_starting_session() {
        let mut port = MockSerial::new(&[]);
        let cancel = crate::CancelContext::none();
        let mut receiver = YmodemReceiver::new(&mut port, &cancel);
        let mut output = Vec::new();

        let result = receiver.receive(0, &mut output, |_, _| {});

        assert!(matches!(result, Err(Error::Ymodem(_))));
        assert!(
            port.write_buf
                .is_empty()
        );
    }
}
