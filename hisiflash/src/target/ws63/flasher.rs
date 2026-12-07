//! WS63 flasher implementation.
//!
//! This module provides the main flasher interface for the WS63 chip.
//!
//! ## Generic Port Support
//!
//! The flasher uses a generic `Port` trait, allowing it to work with different
//! serial port implementations:
//!
//! - **Native platforms**: Uses the `serialport` crate via `NativePort`
//! - **WASM/Web**: Can use Web Serial API via `WebSerialPort` (experimental)
//!
//! ## Example
//!
//! ```rust,no_run
//! use hisiflash::{ChipFamily, Fwpkg};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     // Create flasher using chip abstraction
//!     let mut flasher = ChipFamily::Ws63.create_flasher("/dev/ttyUSB0", 921600, false, 0)?;
//!
//!     // Connect to device
//!     flasher.connect()?;
//!
//!     // Flash firmware
//!     let fwpkg = Fwpkg::from_file("firmware.fwpkg")?;
//!     flasher.flash_fwpkg(&fwpkg, None, &mut |name, current, total| {
//!         println!("Flashing {}: {}/{}", name, current, total);
//!     })?;
//!
//!     Ok(())
//! }
//! ```

use {
    crate::{
        CancelContext,
        error::{Error, Result},
        image::fwpkg::{Fwpkg, FwpkgBinInfo, PartitionType},
        port::Port,
        protocol::{
            seboot::{SebootAck, SebootFrame, find_ack},
            ymodem::{YmodemConfig, YmodemReceiveConfig, YmodemReceiver, YmodemTransfer},
        },
        target::ws63::{
            image_plan::{EraseMode, ImageCommandPlan, PlannedPartition, plan_partitions},
            protocol::DEFAULT_BAUD,
        },
        target::{AtResetProfile, FlashOptions, ResetPolicy},
    },
    log::{debug, info, trace, warn},
    std::{
        io::Write,
        thread,
        time::{Duration, Instant},
    },
};

/// Timeout for waiting for handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Per-read timeout while polling for the Boot ROM handshake response.
#[cfg(test)]
const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_millis(10);

/// Delay after changing baud rate.
///
/// Increased to 300ms to give CH340/CH341 adapters enough time to stabilize
/// after a baud rate switch before YMODEM transfers begin.
const BAUD_CHANGE_DELAY: Duration = Duration::from_millis(300);

/// Delay between partition transfers to prevent serial data stale.
const PARTITION_DELAY: Duration = Duration::from_millis(100);

/// Timeout for waiting for SEBOOT magic response.
const MAGIC_TIMEOUT: Duration = Duration::from_secs(10);

/// BurnTool uses a longer common timeout after each YMODEM transfer completes,
/// because the target may spend noticeable time finalizing the flashed image
/// before emitting the next SEBOOT ACK.
const POST_TRANSFER_MAGIC_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-attempt ACK wait used when a read-only command can safely be resent.
const COMMAND_ACK_RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// Delay between connection retry attempts.
const CONNECT_RETRY_DELAY: Duration = Duration::from_millis(500);

/// AT command used to request a software reset from a running WS63 firmware.
#[cfg(test)]
const AT_RESET_COMMAND: &[u8] = b"AT+RST\r\n";

/// Number of handshake attempts between best-effort AT reset retries.
const AT_RESET_HANDSHAKE_INTERVAL: usize = 100;

/// Maximum number of connection attempts.
const MAX_CONNECT_ATTEMPTS: usize = 7;

/// Maximum number of download retry attempts.
const MAX_DOWNLOAD_RETRIES: usize = 3;

const BAUD_FALLBACKS: &[u32] = &[921_600, 460_800, 230_400, 115_200];

fn lower_fallback_baud(current: u32) -> Option<u32> {
    BAUD_FALLBACKS
        .iter()
        .copied()
        .find(|baud| *baud < current)
}

fn is_interrupted_error(e: &Error) -> bool {
    match e {
        Error::Io(io) => {
            io.kind() == std::io::ErrorKind::Interrupted
                || io.raw_os_error() == Some(4)
                || io
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("interrupted")
        },
        #[cfg(feature = "native")]
        Error::Serial(serial) => {
            matches!(
                serial.kind(),
                serialport::ErrorKind::Io(std::io::ErrorKind::Interrupted)
            ) || serial
                .to_string()
                .to_ascii_lowercase()
                .contains("interrupted")
        },
        _ => e
            .to_string()
            .to_ascii_lowercase()
            .contains("interrupted"),
    }
}

fn sleep_interruptible(cancel: &CancelContext, total: Duration) -> Result<()> {
    const CHUNK: Duration = Duration::from_millis(20);

    let start = Instant::now();
    while start.elapsed() < total {
        cancel.check()?;
        let elapsed = start.elapsed();
        let remain = total.saturating_sub(elapsed);
        thread::sleep(remain.min(CHUNK));
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FwpkgCrcPolicy {
    Verify,
    Skip,
}

/// WS63 flasher.
///
/// Generic over the port type `P`, which must implement the `Port` trait.
/// This allows the flasher to work with different serial port implementations.
pub struct Ws63Flasher<P: Port> {
    port: P,
    target_baud: u32,
    active_baud: u32,
    late_baud: bool,
    finish_without_c: bool,
    prefetched_magic_bytes: Vec<u8>,
    prefetched_ymodem_bytes: Vec<u8>,
    at_reset: Option<AtResetProfile>,
    erase_mode: EraseMode,
    packet_size: usize,
    control_interval: Duration,
    fwpkg_crc_policy: FwpkgCrcPolicy,
    allow_irreversible: bool,
    verbose: u8,
    cancel: CancelContext,
}

// Implementation for any Port type
#[cfg_attr(not(feature = "native"), allow(dead_code))]
impl<P: Port> Ws63Flasher<P> {
    /// Create a new WS63 flasher with an existing port.
    ///
    /// This flasher will NOT respond to Ctrl-C interrupts.
    /// For interruptible flasher, use [`with_cancel`](Self::with_cancel).
    ///
    /// # Arguments
    ///
    /// * `port` - An opened serial port implementing the `Port` trait
    /// * `target_baud` - Target baud rate for data transfer
    #[allow(dead_code)]
    pub fn new(port: P, target_baud: u32) -> Self {
        Self {
            port,
            target_baud,
            active_baud: DEFAULT_BAUD,
            late_baud: false,
            finish_without_c: true,
            prefetched_magic_bytes: Vec::new(),
            prefetched_ymodem_bytes: Vec::new(),
            at_reset: Some(AtResetProfile {
                command: "AT+RST",
                baud_rate: DEFAULT_BAUD,
            }),
            erase_mode: EraseMode::Normal,
            packet_size: 1024,
            control_interval: Duration::from_millis(10),
            fwpkg_crc_policy: FwpkgCrcPolicy::Verify,
            allow_irreversible: false,
            verbose: 0,
            cancel: CancelContext::none(),
        }
    }

    /// Create a new WS63 flasher with custom cancel context.
    ///
    /// Use this when you need custom cancellation behavior (e.g., Ctrl-C support).
    ///
    /// # Arguments
    ///
    /// * `port` - An opened serial port implementing the `Port` trait
    /// * `target_baud` - Target baud rate for data transfer
    /// * `cancel` - Cancellation context for interruptible operations
    ///
    /// # Example
    ///
    /// ```ignore
    /// use hisiflash::CancelContext;
    ///
    /// // Create with global interrupt support
    /// let cancel = hisiflash::cancel_context_from_global();
    /// let flasher = Ws63Flasher::with_cancel(port, 921600, cancel);
    /// ```
    pub fn with_cancel(port: P, target_baud: u32, cancel: CancelContext) -> Self {
        Self {
            port,
            target_baud,
            active_baud: DEFAULT_BAUD,
            late_baud: false,
            finish_without_c: true,
            prefetched_magic_bytes: Vec::new(),
            prefetched_ymodem_bytes: Vec::new(),
            at_reset: Some(AtResetProfile {
                command: "AT+RST",
                baud_rate: DEFAULT_BAUD,
            }),
            erase_mode: EraseMode::Normal,
            packet_size: 1024,
            control_interval: Duration::from_millis(10),
            fwpkg_crc_policy: FwpkgCrcPolicy::Verify,
            allow_irreversible: false,
            verbose: 0,
            cancel,
        }
    }

    /// Set late baud rate change mode.
    ///
    /// In late baud mode, the baud rate is changed after LoaderBoot is loaded,
    /// which may be necessary for some firmware configurations.
    #[must_use]
    pub fn with_late_baud(mut self, late_baud: bool) -> Self {
        self.late_baud = late_baud;
        self
    }

    /// Control whether YMODEM should send the finish block when EOT is ACKed
    /// without a trailing 'C'.
    #[must_use]
    pub fn with_finish_without_c(mut self, finish_without_c: bool) -> Self {
        self.finish_without_c = finish_without_c;
        self
    }

    /// Enable or disable the best-effort AT reset before the first handshake.
    ///
    /// When enabled, the flasher sends `AT+RST` at 115200 baud once before
    /// starting the normal SEBOOT handshake. A regular serial error is logged
    /// and ignored so devices without AT support can still be reset manually.
    /// Cancellation and interrupted I/O are still propagated immediately.
    #[cfg(test)]
    #[must_use]
    pub fn with_at_reset(mut self, enabled: bool) -> Self {
        self.at_reset = enabled.then_some(AtResetProfile {
            command: "AT+RST",
            baud_rate: DEFAULT_BAUD,
        });
        self
    }

    /// Set the chip-specific AT reset command and baud rate.
    #[must_use]
    pub fn with_at_reset_profile(mut self, profile: Option<AtResetProfile>) -> Self {
        self.at_reset = profile;
        self
    }

    /// Apply validated runtime options.
    pub fn configure(&mut self, options: FlashOptions) -> Result<()> {
        let options = options.validate()?;
        match options.before_reset {
            ResetPolicy::Always
                if self
                    .at_reset
                    .is_none() =>
            {
                return Err(Error::Unsupported(
                    "the selected chip profile has no safe AT reset command".into(),
                ));
            },
            ResetPolicy::Auto | ResetPolicy::Always => {},
            ResetPolicy::Never => self.at_reset = None,
        }
        self.erase_mode = options.erase_mode;
        self.packet_size = options.packet_size;
        self.control_interval = options.control_interval;
        self.fwpkg_crc_policy = if options.verify_fwpkg_crc {
            FwpkgCrcPolicy::Verify
        } else {
            FwpkgCrcPolicy::Skip
        };
        self.allow_irreversible = options.allow_irreversible;
        Ok(())
    }

    /// Set verbose output level.
    #[must_use]
    pub fn with_verbose(mut self, verbose: u8) -> Self {
        self.verbose = verbose;
        self
    }

    /// Connect to the device.
    ///
    /// This waits for the device to boot into download mode and performs
    /// the initial handshake with retry mechanism.
    pub fn connect(&mut self) -> Result<()> {
        info!(
            "Waiting for device on {}...",
            self.port
                .name()
        );
        if let Some(profile) = self.at_reset {
            info!(
                "Trying {} at {} baud before the Boot ROM handshake.",
                profile.command, profile.baud_rate
            );
        }
        info!("If needed, reset the device manually to enter download mode.");

        for attempt in 1..=MAX_CONNECT_ATTEMPTS {
            self.cancel
                .check()?;

            if attempt > 1 {
                info!("Connection attempt {attempt}/{MAX_CONNECT_ATTEMPTS}");
            }

            match self.try_connect(
                self.at_reset
                    .is_some(),
            ) {
                Ok(()) => {
                    return Ok(());
                },
                Err(e) => {
                    if is_interrupted_error(&e) {
                        return Err(e);
                    }

                    if attempt < MAX_CONNECT_ATTEMPTS {
                        warn!("Connection failed (attempt {attempt}/{MAX_CONNECT_ATTEMPTS}): {e}");
                        sleep_interruptible(&self.cancel, CONNECT_RETRY_DELAY)?;
                        self.port
                            .clear_buffers()?;
                    } else {
                        return Err(e);
                    }
                },
            }
        }

        Err(Error::Timeout(format!(
            "Connection failed after {MAX_CONNECT_ATTEMPTS} attempts"
        )))
    }

    /// Single connection attempt.
    fn try_connect(&mut self, try_at_reset: bool) -> Result<()> {
        let original_timeout = self
            .port
            .timeout();
        let handshake_read_timeout = self.control_interval;
        if original_timeout != handshake_read_timeout {
            self.port
                .set_timeout(handshake_read_timeout)?;
        }

        let result = self.try_connect_inner(try_at_reset);
        let restore_result = if original_timeout != handshake_read_timeout {
            self.port
                .set_timeout(original_timeout)
        } else {
            Ok(())
        };

        match (result, restore_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(err), Ok(())) => Err(err),
            (Ok(()), Err(restore_err)) => Err(restore_err),
            (Err(err), Err(restore_err)) => {
                warn!("Could not restore serial timeout after handshake: {restore_err}");
                Err(err)
            },
        }
    }

    fn try_connect_inner(&mut self, try_at_reset: bool) -> Result<()> {
        self.cancel
            .check()?;

        self.port
            .clear_buffers()?;

        if try_at_reset {
            self.try_at_reset_before_connect()?;
        }
        let start = Instant::now();
        let handshake_frame = SebootFrame::handshake(self.handshake_baud());
        let handshake_data = handshake_frame.build();
        let mut handshake_response = Vec::with_capacity(SebootAck::FRAME_LEN);
        let mut handshake_count = 0usize;

        // Send handshake frames repeatedly until we get a response
        while start.elapsed() < HANDSHAKE_TIMEOUT {
            self.cancel
                .check()?;

            if try_at_reset
                && handshake_count > 0
                && handshake_count % AT_RESET_HANDSHAKE_INTERVAL == 0
            {
                self.try_at_reset_before_connect()?;
            }

            // Send handshake
            if let Err(e) = self
                .port
                .write_all(&handshake_data)
            {
                if e.kind() == std::io::ErrorKind::Interrupted {
                    return Err(Error::Io(e));
                }
                trace!("Write error (ignoring): {e}");
            }
            if let Err(e) = self
                .port
                .flush()
            {
                if e.kind() == std::io::ErrorKind::Interrupted {
                    return Err(Error::Io(e));
                }
            }
            handshake_count += 1;

            sleep_interruptible(&self.cancel, self.control_interval)?;

            // Check for response
            let mut buf = [0u8; 256];
            match self
                .port
                .read(&mut buf)
            {
                Ok(n) if n > 0 => {
                    trace!("Received {n} bytes");
                    handshake_response.extend_from_slice(&buf[..n]);
                    while let Some(matched) = find_ack(&handshake_response) {
                        if !matched
                            .ack
                            .is_success()
                        {
                            trace!(
                                "Boot ROM rejected handshake with result 0x{:02X}, status 0x{:02X}",
                                matched
                                    .ack
                                    .result,
                                matched
                                    .ack
                                    .error_code
                            );
                            handshake_response.drain(..matched.end);
                            continue;
                        }
                        self.prefetched_ymodem_bytes
                            .extend_from_slice(&handshake_response[matched.end..]);
                        info!("Handshake successful!");

                        // Change baud rate if not in late mode
                        if !self.late_baud && self.target_baud != DEFAULT_BAUD {
                            self.change_baud_rate(self.target_baud)?;
                        } else {
                            self.active_baud = DEFAULT_BAUD;
                        }

                        return Ok(());
                    }

                    // Keep only enough trailing bytes to match an ACK split
                    // across consecutive serial reads.
                    let keep = SebootAck::FRAME_LEN.saturating_sub(1);
                    if handshake_response.len() > keep {
                        let discard = handshake_response.len() - keep;
                        handshake_response.drain(..discard);
                    }
                },
                Ok(_) => {},
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {},
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::Interrupted {
                        return Err(Error::Io(e));
                    }
                    trace!("Read error (ignoring): {e}");
                },
            }
        }

        Err(Error::Timeout(format!(
            "No response after {} seconds",
            HANDSHAKE_TIMEOUT.as_secs()
        )))
    }

    /// Best-effort reset of a running firmware before entering Boot ROM.
    fn try_at_reset_before_connect(&mut self) -> Result<()> {
        self.cancel
            .check()?;

        let Some(profile) = self.at_reset else {
            return Ok(());
        };

        if self
            .port
            .baud_rate()
            != profile.baud_rate
        {
            if let Err(err) = self
                .port
                .set_baud_rate(profile.baud_rate)
            {
                if is_interrupted_error(&err) {
                    return Err(err);
                }
                warn!(
                    "Could not switch to {} baud for AT reset ({err}); continuing \
                     with the normal handshake",
                    profile.baud_rate
                );
                self.restore_default_baud_after_at()?;
                return Ok(());
            }
        }
        self.active_baud = profile.baud_rate;

        if let Err(err) = self.write_at_reset_command(
            profile
                .command
                .as_bytes(),
        ) {
            if is_interrupted_error(&err) {
                return Err(err);
            }
            warn!(
                "AT reset attempt failed ({err}); continuing with the normal bootloader handshake"
            );
            self.restore_default_baud_after_at()?;
            return Ok(());
        }

        debug!(
            "{} sent; continuing immediately without waiting for an OK response",
            profile.command
        );

        self.restore_default_baud_after_at()
    }

    fn restore_default_baud_after_at(&mut self) -> Result<()> {
        if self
            .port
            .baud_rate()
            != DEFAULT_BAUD
        {
            self.port
                .set_baud_rate(DEFAULT_BAUD)?;
        }
        self.active_baud = DEFAULT_BAUD;
        Ok(())
    }

    fn write_at_reset_command(&mut self, command: &[u8]) -> Result<()> {
        let mut command_with_line_end = Vec::with_capacity(command.len() + 2);
        command_with_line_end.extend_from_slice(command);
        if !command.ends_with(b"\n") {
            if !command.ends_with(b"\r") {
                command_with_line_end.push(b'\r');
            }
            command_with_line_end.push(b'\n');
        }

        let mut written = 0;
        while written < command_with_line_end.len() {
            self.cancel
                .check()?;
            match self
                .port
                .write(&command_with_line_end[written..])
            {
                Ok(0) => {
                    return Err(Error::Io(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "failed to write AT reset command",
                    )));
                },
                Ok(count) => written += count,
                Err(err) => return Err(Error::Io(err)),
            }
        }

        self.port
            .flush()
            .map_err(Error::Io)
    }

    fn handshake_baud(&self) -> u32 {
        if self.late_baud {
            DEFAULT_BAUD
        } else {
            self.target_baud
        }
    }

    /// Change the baud rate.
    fn change_baud_rate(&mut self, baud: u32) -> Result<()> {
        self.cancel
            .check()?;

        info!("Changing baud rate to {baud}");

        // Send baud rate change command
        let frame = SebootFrame::set_baud_rate(baud);
        self.send_command_expect_ack(&frame, POST_TRANSFER_MAGIC_TIMEOUT)?;

        // Change local baud rate
        self.port
            .set_baud_rate(baud)?;

        // Clear buffers
        sleep_interruptible(&self.cancel, BAUD_CHANGE_DELAY)?;
        self.port
            .clear_buffers()?;

        self.active_baud = baud;
        debug!("Baud rate changed to {baud}");
        Ok(())
    }

    fn lower_baud_for_retry(&mut self, failed_name: &str, err: &Error) -> Result<bool> {
        let current_baud = self
            .port
            .baud_rate();
        self.active_baud = current_baud;
        let Some(next_baud) = lower_fallback_baud(current_baud) else {
            return Ok(false);
        };

        warn!(
            "Download for {failed_name} failed at {current_baud} baud: {err}; retrying at \
             {next_baud} baud"
        );
        self.change_baud_rate(next_baud)?;
        Ok(true)
    }

    /// Send a command frame.
    fn send_command(&mut self, frame: &SebootFrame) -> Result<()> {
        let data = frame.build();
        trace!(
            "Sending command {:?}: {} bytes",
            frame.command_type(),
            data.len()
        );

        self.port
            .write_all(&data)?;
        self.port
            .flush()?;

        Ok(())
    }

    fn send_command_expect_ack(
        &mut self,
        frame: &SebootFrame,
        timeout: Duration,
    ) -> Result<SebootAck> {
        self.send_command(frame)?;
        sleep_interruptible(&self.cancel, self.control_interval)?;
        self.wait_for_ack(timeout)
    }

    /// Send a read-only command again when either the command frame or its ACK
    /// was lost. A CRC-valid rejection is definitive and is never retried.
    fn send_command_expect_ack_retrying(
        &mut self,
        frame: &SebootFrame,
        total_timeout: Duration,
        attempt_timeout: Duration,
    ) -> Result<SebootAck> {
        let start = Instant::now();
        let mut attempt = 0usize;

        loop {
            self.cancel
                .check()?;
            attempt += 1;
            self.send_command(frame)?;
            sleep_interruptible(&self.cancel, self.control_interval)?;

            let remaining = total_timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(Error::Timeout(format!(
                    "Timeout waiting for SEBOOT command ACK after {attempt} attempts"
                )));
            }

            match self.wait_for_ack(remaining.min(attempt_timeout)) {
                Ok(ack) => return Ok(ack),
                Err(Error::Timeout(_)) if start.elapsed() < total_timeout => {
                    debug!("SEBOOT ACK attempt {attempt} timed out; resending read-only command");
                },
                Err(error) => return Err(error),
            }
        }
    }

    /// Wait for SEBOOT magic (0xDEADBEEF) response from device.
    ///
    /// After LoaderBoot YMODEM transfer or after sending a download command,
    /// the device responds with a SEBOOT frame starting with the magic bytes.
    /// This function reads bytes until the magic sequence is found, then
    /// drains the remaining frame data.
    fn wait_for_ack(&mut self, timeout: Duration) -> Result<SebootAck> {
        let start = Instant::now();
        let mut collected = std::mem::take(&mut self.prefetched_magic_bytes);

        debug!("Waiting for CRC-valid SEBOOT ACK...");

        loop {
            self.cancel
                .check()?;

            if let Some(matched) = find_ack(&collected) {
                let remainder = collected[matched.end..].to_vec();
                if !remainder.is_empty() {
                    trace!("wait_for_ack remainder: {remainder:02X?}");
                    self.prefetched_ymodem_bytes
                        .extend(remainder);
                }
                if !matched
                    .ack
                    .is_success()
                {
                    return Err(Error::CommandRejected {
                        result: matched
                            .ack
                            .result,
                        status: matched
                            .ack
                            .error_code,
                    });
                }
                debug!("Received valid SEBOOT ACK");
                return Ok(matched.ack);
            }

            if start.elapsed() >= timeout {
                break;
            }

            // Every complete ACK has already been scanned above. Retaining
            // only a possible partial frame bounds noise without discarding a
            // newly read ACK before it can be inspected.
            if collected.len() > 512 {
                let keep_from = collected
                    .len()
                    .saturating_sub(SebootAck::FRAME_LEN - 1);
                collected.drain(..keep_from);
            }

            let mut buf = [0u8; 64];
            match self
                .port
                .read(&mut buf)
            {
                Ok(n) if n > 0 => {
                    trace!("wait_for_ack chunk: {:02X?}", &buf[..n]);
                    collected.extend_from_slice(&buf[..n]);
                },
                Ok(_) => {},
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {},
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::Interrupted {
                        return Err(Error::Io(e));
                    }
                    return Err(Error::Io(e));
                },
            }
        }

        if collected.len() > SebootAck::FRAME_LEN - 1 {
            let keep_from = collected.len() - (SebootAck::FRAME_LEN - 1);
            collected.drain(..keep_from);
        }
        self.prefetched_magic_bytes = collected;

        Err(Error::Timeout(
            "Timeout waiting for a valid SEBOOT ACK".into(),
        ))
    }

    /// Transfer LoaderBoot via YMODEM without sending a download command.
    ///
    /// After handshake, the device enters YMODEM mode directly for LoaderBoot.
    /// No download command (0xD2) should be sent. This matches the official
    /// fbb_burntool behavior where LOADER type partitions skip the download
    /// command and go straight to YMODEM transfer.
    fn transfer_loaderboot<F>(&mut self, name: &str, data: &[u8], progress: &mut F) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        self.cancel
            .check()?;

        debug!(
            "Transferring LoaderBoot {} ({} bytes) via YMODEM",
            name,
            data.len()
        );

        let config = YmodemConfig {
            char_timeout: Duration::from_secs(1),
            c_timeout: Duration::from_secs(30),
            max_retries: 10,
            finish_without_c: self.finish_without_c,
            verbose: self.verbose,
        };

        let prefetched_input = std::mem::take(&mut self.prefetched_ymodem_bytes);
        let mut ymodem = YmodemTransfer::with_config(&mut self.port, config, &self.cancel)
            .with_prefetched_input(prefetched_input);
        ymodem.transfer(name, data, |current, total| {
            progress(name, current, total);
        })?;
        self.prefetched_magic_bytes = ymodem.take_trailing_data();

        debug!("LoaderBoot transfer complete");
        Ok(())
    }

    /// Flash a FWPKG firmware package.
    ///
    /// # Arguments
    ///
    /// * `fwpkg` - The firmware package to flash
    /// * `filter` - Optional filter for partition names (None = flash all)
    /// * `progress` - Progress callback (partition_name, current_bytes,
    ///   total_bytes)
    pub fn flash_fwpkg<F>(
        &mut self,
        fwpkg: &Fwpkg,
        filter: Option<&[&str]>,
        mut progress: F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        self.cancel
            .check()?;
        let plan = self.plan_fwpkg(fwpkg, filter)?;
        self.execute_fwpkg_plan(fwpkg, &plan, None, &mut progress)
    }

    /// Flash a typed FWPKG using an external LoaderBoot image.
    pub fn flash_fwpkg_with_loader<F>(
        &mut self,
        loaderboot: &[u8],
        fwpkg: &Fwpkg,
        filter: Option<&[&str]>,
        mut progress: F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        self.cancel
            .check()?;
        if fwpkg
            .loaderboot()
            .is_some()
        {
            return Err(Error::InvalidFwpkg(
                "external LoaderBoot must only be used with an app-only FWPKG".into(),
            ));
        }
        let plan = self.plan_fwpkg(fwpkg, filter)?;
        self.execute_fwpkg_plan(fwpkg, &plan, Some(loaderboot), &mut progress)
    }

    fn plan_fwpkg<'a>(
        &self,
        fwpkg: &'a Fwpkg,
        filter: Option<&[&str]>,
    ) -> Result<Vec<PlannedPartition<'a>>> {
        if fwpkg
            .bins
            .len()
            != usize::from(
                fwpkg
                    .header
                    .cnt,
            )
        {
            return Err(Error::InvalidFwpkg(format!(
                "descriptor count changed after parsing: header declares {}, package exposes {}",
                fwpkg
                    .header
                    .cnt,
                fwpkg
                    .bins
                    .len()
            )));
        }
        if self.fwpkg_crc_policy == FwpkgCrcPolicy::Verify {
            fwpkg.verify_crc()?;
        }

        let selected = fwpkg
            .bins
            .iter()
            .filter(|bin| {
                bin.is_loaderboot()
                    || filter.is_none_or(|names| {
                        names
                            .iter()
                            .any(|name| {
                                bin.name
                                    .contains(name)
                            })
                    })
            });
        let plan = plan_partitions(selected, self.erase_mode)?;
        for entry in &plan {
            if entry.command == ImageCommandPlan::Skip {
                continue;
            }
            let data = fwpkg.bin_data(entry.bin)?;
            if data.is_empty() {
                return Err(Error::InvalidFwpkg(format!(
                    "partition '{}' must not be empty",
                    entry
                        .bin
                        .name
                )));
            }
        }
        if !self.allow_irreversible
            && plan
                .iter()
                .any(|entry| matches!(entry.command, ImageCommandPlan::OtpEfuse { .. }))
        {
            return Err(Error::Unsupported(
                "FWPKG contains OTP/eFuse data; pass --allow-irreversible to authorize the write"
                    .into(),
            ));
        }
        Ok(plan)
    }

    fn execute_fwpkg_plan<F>(
        &mut self,
        fwpkg: &Fwpkg,
        plan: &[PlannedPartition<'_>],
        external_loaderboot: Option<&[u8]>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        if external_loaderboot.is_some_and(<[u8]>::is_empty) {
            return Err(Error::InvalidFwpkg(
                "external LoaderBoot image must not be empty".into(),
            ));
        }

        if let Some(loader) = plan
            .iter()
            .find(|entry| entry.command == ImageCommandPlan::Loader)
        {
            info!(
                "Flashing LoaderBoot: {}",
                loader
                    .bin
                    .name
            );
            self.transfer_loaderboot(
                &loader
                    .bin
                    .name,
                fwpkg.bin_data(loader.bin)?,
                progress,
            )?;
            self.wait_for_ack(POST_TRANSFER_MAGIC_TIMEOUT)?;
        } else if let Some(loaderboot) = external_loaderboot {
            info!("Flashing external LoaderBoot ({} bytes)", loaderboot.len());
            self.transfer_loaderboot("loaderboot", loaderboot, progress)?;
            self.wait_for_ack(POST_TRANSFER_MAGIC_TIMEOUT)?;
        } else {
            return Err(Error::InvalidFwpkg(
                "app-only FWPKG requires an external LoaderBoot image".into(),
            ));
        }

        if self.late_baud && self.target_baud != DEFAULT_BAUD {
            self.change_baud_rate(self.target_baud)?;
        }

        for entry in plan
            .iter()
            .filter(|entry| entry.command != ImageCommandPlan::Loader)
        {
            self.cancel
                .check()?;
            info!(
                "Flashing partition: {} -> 0x{:08X}",
                entry
                    .bin
                    .name,
                entry
                    .bin
                    .burn_addr
            );
            let data = fwpkg.bin_data(entry.bin)?;
            self.download_planned(
                &entry
                    .bin
                    .name,
                data,
                entry.command,
                progress,
            )?;
            sleep_interruptible(&self.cancel, PARTITION_DELAY)?;
        }

        info!("Flashing complete!");
        Ok(())
    }

    /// Download a single binary to flash with retry mechanism.
    #[cfg(test)]
    #[allow(clippy::cast_possible_truncation)]
    fn download_binary<F>(
        &mut self,
        name: &str,
        data: &[u8],
        addr: u32,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        let plan = self.raw_flash_plan(data, addr)?;
        self.download_planned(name, data, plan, progress)
    }

    #[cfg(test)]
    fn raw_flash_plan(&self, data: &[u8], addr: u32) -> Result<ImageCommandPlan> {
        let length = u32::try_from(data.len()).map_err(|_| {
            Error::Protocol(format!("Firmware too large ({} bytes > 4GB)", data.len()))
        })?;
        let aligned = length
            .checked_add(0xFFF)
            .ok_or_else(|| Error::Protocol("firmware erase size overflows u32".into()))?
            & !0xFFF;
        let erase_size = match self.erase_mode {
            EraseMode::Normal | EraseMode::Maintenance => aligned,
            EraseMode::EraseAll => u32::MAX,
            EraseMode::NoErase => 0,
        };
        Ok(ImageCommandPlan::Flash {
            address: addr,
            length,
            erase_size,
            format: crate::protocol::seboot::FlashFormat::Normal,
        })
    }

    fn download_planned<F>(
        &mut self,
        name: &str,
        data: &[u8],
        plan: ImageCommandPlan,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        self.cancel
            .check()?;

        let irreversible = matches!(plan, ImageCommandPlan::OtpEfuse { .. });
        let mut last_error = None;

        for attempt in 1..=MAX_DOWNLOAD_RETRIES {
            self.cancel
                .check()?;

            match self.try_download_planned(name, data, plan, progress) {
                Ok(()) => {
                    return Ok(());
                },
                Err(e) => {
                    if is_interrupted_error(&e) || crate::is_interrupted_requested() {
                        return Err(e);
                    }

                    if matches!(
                        e,
                        Error::CommandRejected { .. }
                            | Error::InvalidFwpkg(_)
                            | Error::Unsupported(_)
                            | Error::Config(_)
                    ) {
                        return Err(e);
                    }

                    if irreversible {
                        return Err(Error::Protocol(format!(
                            "OTP/eFuse write state is unknown after the command was issued; not retrying: {e}"
                        )));
                    }

                    if attempt < MAX_DOWNLOAD_RETRIES {
                        let lowered = self.lower_baud_for_retry(name, &e)?;
                        if !lowered {
                            warn!(
                                "Download failed for {name} (attempt \
                                 {attempt}/{MAX_DOWNLOAD_RETRIES}): {e}"
                            );
                            warn!("Retrying...");
                        }
                        last_error = Some(e);

                        // Clear buffers and wait before retry
                        let _ = self
                            .port
                            .clear_buffers();
                        sleep_interruptible(&self.cancel, CONNECT_RETRY_DELAY)?;
                    } else {
                        return Err(e);
                    }
                },
            }
        }

        // Use unwrap_or_else to ensure we never lose error information
        Err(last_error.unwrap_or_else(|| {
            Error::Protocol("Download failed after all retries (no error captured)".into())
        }))
    }

    /// Single attempt to download a binary.
    #[cfg(test)]
    fn try_download_binary<F>(
        &mut self,
        name: &str,
        data: &[u8],
        addr: u32,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        let plan = self.raw_flash_plan(data, addr)?;
        self.try_download_planned(name, data, plan, progress)
    }

    fn try_download_planned<F>(
        &mut self,
        name: &str,
        data: &[u8],
        plan: ImageCommandPlan,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        self.cancel
            .check()?;

        let len = u32::try_from(data.len()).map_err(|_| {
            Error::Protocol(format!("Firmware too large ({} bytes > 4GB)", data.len()))
        })?;

        let planned_len = match plan {
            ImageCommandPlan::Flash { length, .. }
            | ImageCommandPlan::Factory { length, .. }
            | ImageCommandPlan::Nv { length, .. }
            | ImageCommandPlan::OtpEfuse { length }
            | ImageCommandPlan::Version { length } => length,
            ImageCommandPlan::Loader | ImageCommandPlan::Skip => {
                return Err(Error::Protocol(format!(
                    "partition {name} has no download command"
                )));
            },
        };
        if len != planned_len {
            return Err(Error::InvalidFwpkg(format!(
                "partition '{name}' declares {planned_len} bytes but contains {len} bytes"
            )));
        }

        debug!("Downloading {name} ({} bytes) with {plan:?}", data.len());

        let frame = plan
            .frame()
            .ok_or_else(|| {
                Error::Protocol(format!("partition {name} has no SEBOOT command frame"))
            })?;
        self.send_command_expect_ack(&frame, POST_TRANSFER_MAGIC_TIMEOUT)?;

        // Transfer using YMODEM
        // Note: ymodem.transfer() internally calls wait_for_c(), so we don't need
        // to call it here. The device sends 'C' after the ACK frame.
        let config = YmodemConfig {
            char_timeout: Duration::from_secs(1),
            c_timeout: Duration::from_secs(30),
            max_retries: 10,
            finish_without_c: self.finish_without_c,
            verbose: self.verbose,
        };

        let prefetched_input = std::mem::take(&mut self.prefetched_ymodem_bytes);
        let mut ymodem = YmodemTransfer::with_config(&mut self.port, config, &self.cancel)
            .with_prefetched_input(prefetched_input)
            .with_packet_size(self.packet_size)?;
        ymodem.transfer(name, data, |current, total| {
            progress(name, current, total);
        })?;
        self.prefetched_magic_bytes = ymodem.take_trailing_data();

        // BurnTool waits for a SEBOOT ACK after each partition transfer before
        // issuing the next download command. BS2X requires the same sequencing.
        self.wait_for_ack(POST_TRANSFER_MAGIC_TIMEOUT)?;

        debug!("{name} transfer complete");
        Ok(())
    }

    /// Write raw binary data to flash.
    ///
    /// # Arguments
    ///
    /// * `loaderboot` - LoaderBoot binary data (required for first-stage boot)
    /// * `bins` - List of (data, address) pairs to flash
    pub fn write_bins(&mut self, loaderboot: &[u8], bins: &[(&[u8], u32)]) -> Result<()> {
        self.cancel
            .check()?;
        if loaderboot.is_empty() {
            return Err(Error::InvalidFwpkg(
                "LoaderBoot image must not be empty".into(),
            ));
        }

        let descriptors: Vec<FwpkgBinInfo> = bins
            .iter()
            .enumerate()
            .map(|(index, (data, address))| {
                let length = u32::try_from(data.len()).map_err(|_| {
                    Error::Protocol(format!(
                        "binary_{index} is too large ({} bytes > 4GB)",
                        data.len()
                    ))
                })?;
                Ok(FwpkgBinInfo {
                    name: format!("binary_{index}"),
                    offset: 0,
                    length,
                    burn_addr: *address,
                    burn_size: length,
                    partition_type: PartitionType::Normal,
                })
            })
            .collect::<Result<_>>()?;
        let plan = plan_partitions(descriptors.iter(), self.erase_mode)?;

        info!("Writing LoaderBoot ({} bytes)", loaderboot.len());

        // Transfer LoaderBoot (no download command)
        self.transfer_loaderboot("loaderboot", loaderboot, &mut |_, _, _| {})?;

        // Wait for LoaderBoot to initialize
        self.wait_for_ack(MAGIC_TIMEOUT)?;

        // Change baud rate if in late mode
        if self.late_baud && self.target_baud != DEFAULT_BAUD {
            self.change_baud_rate(self.target_baud)?;
        }

        // Download remaining binaries
        for (entry, (data, _addr)) in plan
            .iter()
            .zip(bins.iter())
        {
            self.cancel
                .check()?;

            info!(
                "Writing {} ({} bytes) to 0x{:08X}",
                entry
                    .bin
                    .name,
                data.len(),
                entry
                    .bin
                    .burn_addr
            );
            self.download_planned(
                &entry
                    .bin
                    .name,
                data,
                entry.command,
                &mut |_, _, _| {},
            )?;

            // Inter-partition delay
            sleep_interruptible(&self.cancel, PARTITION_DELAY)?;
        }

        Ok(())
    }

    /// Read a bounded flash range through LoaderBoot and YMODEM-1K.
    pub fn read_flash<F>(
        &mut self,
        loaderboot: &[u8],
        address: u32,
        size: u32,
        output: &mut dyn Write,
        mut progress: F,
    ) -> Result<()>
    where
        F: FnMut(&str, usize, usize),
    {
        self.cancel
            .check()?;
        if size == 0 {
            return Err(Error::Config(
                "flash readback size must be greater than zero".into(),
            ));
        }
        address
            .checked_add(size - 1)
            .ok_or_else(|| Error::Config("flash readback range overflows u32".into()))?;
        if loaderboot.is_empty() {
            return Err(Error::InvalidFwpkg(
                "flash readback requires a non-empty LoaderBoot image".into(),
            ));
        }

        self.transfer_loaderboot("loaderboot", loaderboot, &mut |_, _, _| {})?;
        self.wait_for_ack(POST_TRANSFER_MAGIC_TIMEOUT)?;
        if self.late_baud && self.target_baud != DEFAULT_BAUD {
            self.change_baud_rate(self.target_baud)?;
        }

        let frame = SebootFrame::upload_data(address, size);
        self.send_command_expect_ack_retrying(
            &frame,
            POST_TRANSFER_MAGIC_TIMEOUT,
            COMMAND_ACK_RETRY_INTERVAL,
        )?;

        let original_timeout = self
            .port
            .timeout();
        let receive_timeout = Duration::from_millis(100);
        if original_timeout != receive_timeout {
            self.port
                .set_timeout(receive_timeout)?;
        }

        let receive_result = {
            let config = YmodemReceiveConfig {
                packet_timeout: Duration::from_secs(1),
                max_retries: 10,
            };
            let prefetched_input = std::mem::take(&mut self.prefetched_ymodem_bytes);
            let mut receiver = YmodemReceiver::with_config(&mut self.port, config, &self.cancel)
                .with_prefetched_input(prefetched_input);
            receiver.receive(size as usize, output, |current, total| {
                progress("readback", current, total);
            })
        };

        let restore_result = if original_timeout != receive_timeout {
            self.port
                .set_timeout(original_timeout)
        } else {
            Ok(())
        };
        match restore_result {
            Ok(()) => receive_result,
            Err(restore_err) => match receive_result {
                Ok(()) => Err(restore_err),
                Err(receive_err) => {
                    warn!("Could not restore serial timeout after readback: {restore_err}");
                    Err(receive_err)
                },
            },
        }
    }

    /// Erase entire flash.
    pub fn erase_all(&mut self) -> Result<()> {
        self.cancel
            .check()?;

        info!("Erasing entire flash...");

        let frame = SebootFrame::erase_all();
        self.send_command_expect_ack(&frame, Duration::from_secs(60))?;

        info!("Flash erased");
        Ok(())
    }

    /// Reset the device.
    pub fn reset(&mut self) -> Result<()> {
        self.cancel
            .check()?;

        info!("Resetting device...");

        let frame = SebootFrame::reset();
        self.send_command(&frame)?;

        Ok(())
    }
}

// Native-specific convenience functions
#[cfg(feature = "native")]
mod native_impl {
    use {
        super::{
            DEFAULT_BAUD, Duration, Error, Result, Ws63Flasher, debug, sleep_interruptible, warn,
        },
        crate::port::NativePort,
    };

    impl Ws63Flasher<NativePort> {
        /// Create a new WS63 flasher by opening a serial port.
        ///
        /// This is a convenience function for native platforms that opens
        /// the port with default settings.
        ///
        /// # Arguments
        ///
        /// * `port_name` - Serial port name (e.g., "/dev/ttyUSB0" or "COM3")
        /// * `target_baud` - Target baud rate for data transfer
        pub fn open(port_name: &str, target_baud: u32) -> Result<Self> {
            Self::open_with_retry(port_name, target_baud)
        }

        /// Open a serial port with full configuration (P0: 完整配置支持).
        ///
        /// This allows customization of all serial port parameters.
        ///
        /// # Arguments
        ///
        /// * `config` - Serial port configuration
        pub fn open_with_config(config: crate::port::SerialConfig) -> Result<Self> {
            Self::open_with_config_retry(config)
        }

        /// Open serial port with full config and retry mechanism.
        #[allow(clippy::needless_pass_by_value)]
        fn open_with_config_retry(config: crate::port::SerialConfig) -> Result<Self> {
            const MAX_OPEN_PORT_ATTEMPTS: usize = 3;
            const OPEN_RETRY_DELAY: Duration = Duration::from_millis(500);

            let mut last_error = None;

            for attempt in 1..=MAX_OPEN_PORT_ATTEMPTS {
                match NativePort::open(&config) {
                    Ok(port) => {
                        if attempt > 1 {
                            debug!("Port opened on attempt {attempt}");
                        }
                        let mut flasher = Self::with_cancel(
                            port,
                            config.baud_rate,
                            crate::cancel_context_from_global(),
                        );
                        flasher.active_baud = config.baud_rate;
                        return Ok(flasher);
                    },
                    Err(e) => {
                        warn!(
                            "Failed to open port {} (attempt {}/{}): {e}",
                            config.port_name, attempt, MAX_OPEN_PORT_ATTEMPTS
                        );
                        last_error = Some(e);

                        if attempt < MAX_OPEN_PORT_ATTEMPTS {
                            sleep_interruptible(
                                &crate::cancel_context_from_global(),
                                OPEN_RETRY_DELAY,
                            )?;
                        }
                    },
                }
            }

            Err(last_error.unwrap_or_else(|| {
                Error::Config(format!(
                    "Failed to open port after {MAX_OPEN_PORT_ATTEMPTS} attempts"
                ))
            }))
        }

        /// Open serial port with retry mechanism.
        fn open_with_retry(port_name: &str, target_baud: u32) -> Result<Self> {
            const MAX_OPEN_PORT_ATTEMPTS: usize = 3;
            const OPEN_RETRY_DELAY: Duration = Duration::from_millis(500);

            let mut last_error = None;

            for attempt in 1..=MAX_OPEN_PORT_ATTEMPTS {
                let config = crate::port::SerialConfig::new(port_name, DEFAULT_BAUD);
                match NativePort::open(&config) {
                    Ok(port) => {
                        if attempt > 1 {
                            debug!("Port opened on attempt {attempt}");
                        }
                        return Ok(Self::with_cancel(
                            port,
                            target_baud,
                            crate::cancel_context_from_global(),
                        ));
                    },
                    Err(e) => {
                        warn!(
                            "Failed to open port {port_name} (attempt \
                             {attempt}/{MAX_OPEN_PORT_ATTEMPTS}): {e}"
                        );
                        last_error = Some(e);

                        if attempt < MAX_OPEN_PORT_ATTEMPTS {
                            sleep_interruptible(
                                &crate::cancel_context_from_global(),
                                OPEN_RETRY_DELAY,
                            )?;
                        }
                    },
                }
            }

            Err(last_error.unwrap_or_else(|| {
                Error::Config(format!(
                    "Failed to open port {port_name} after {MAX_OPEN_PORT_ATTEMPTS} attempts"
                ))
            }))
        }
    }
}

impl<P: Port> crate::target::Flasher for Ws63Flasher<P> {
    fn configure(&mut self, options: FlashOptions) -> Result<()> {
        Ws63Flasher::configure(self, options)
    }

    fn connect(&mut self) -> Result<()> {
        self.connect()
    }

    fn flash_fwpkg(
        &mut self,
        fwpkg: &Fwpkg,
        filter: Option<&[&str]>,
        progress: &mut dyn FnMut(&str, usize, usize),
    ) -> Result<()> {
        self.flash_fwpkg(fwpkg, filter, |name, current, total| {
            progress(name, current, total);
        })
    }

    fn flash_fwpkg_with_loader(
        &mut self,
        loaderboot: &[u8],
        fwpkg: &Fwpkg,
        filter: Option<&[&str]>,
        progress: &mut dyn FnMut(&str, usize, usize),
    ) -> Result<()> {
        self.flash_fwpkg_with_loader(loaderboot, fwpkg, filter, |name, current, total| {
            progress(name, current, total);
        })
    }

    fn write_bins(&mut self, loaderboot: &[u8], bins: &[(&[u8], u32)]) -> Result<()> {
        self.write_bins(loaderboot, bins)
    }

    fn erase_all(&mut self) -> Result<()> {
        self.erase_all()
    }

    fn read_flash(
        &mut self,
        loaderboot: &[u8],
        address: u32,
        size: u32,
        output: &mut dyn Write,
        progress: &mut dyn FnMut(&str, usize, usize),
    ) -> Result<()> {
        self.read_flash(loaderboot, address, size, output, |name, current, total| {
            progress(name, current, total);
        })
    }

    fn reset(&mut self) -> Result<()> {
        self.reset()
    }

    fn connection_baud(&self) -> u32 {
        DEFAULT_BAUD
    }

    fn target_baud(&self) -> Option<u32> {
        Some(self.target_baud)
    }

    fn close(&mut self) {
        // Close the underlying port to release resources
        // This is important for proper cleanup after reset
        let _ = self
            .port
            .close();
    }

    #[cfg(feature = "native")]
    fn into_monitor(self: Box<Self>, baud_rate: u32) -> Result<crate::monitor::MonitorSession> {
        let Self { port, .. } = *self;
        port.into_monitor_session(baud_rate)
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::{
            port::Port,
            protocol::seboot::{CommandType, FlashFormat, SebootAck, SebootFrame},
        },
        std::{
            io::{Read, Write},
            sync::{Arc, Mutex},
        },
    };

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum MockEvent {
        SetTimeout(Duration),
        SetBaud(u32),
        Clear,
        Write(Vec<u8>),
        Flush,
    }

    /// Mock port implementation for testing without real hardware.
    ///
    /// This implementation uses an internal buffer to simulate serial port
    /// behavior, allowing unit tests to run without actual hardware.
    #[derive(Clone)]
    struct MockPort {
        name: String,
        baud_rate: u32,
        timeout: Duration,
        max_read_size: usize,
        read_buffer: Arc<Mutex<Vec<u8>>>,
        write_buffer: Arc<Mutex<Vec<u8>>>,
        events: Arc<Mutex<Vec<MockEvent>>>,
        next_write_error: Arc<Mutex<Option<std::io::ErrorKind>>>,
        handshake_response: Option<Vec<u8>>,
        at_resets_before_handshake: usize,
        at_reset_writes: usize,
        command_response: Option<(usize, Vec<u8>)>,
        seboot_command_writes: usize,
        dtr: bool,
        rts: bool,
    }

    impl MockPort {
        fn new(name: &str) -> Self {
            Self {
                name: name.to_string(),
                baud_rate: 115200,
                timeout: Duration::from_secs(1),
                max_read_size: 1,
                read_buffer: Arc::new(Mutex::new(Vec::new())),
                write_buffer: Arc::new(Mutex::new(Vec::new())),
                events: Arc::new(Mutex::new(Vec::new())),
                next_write_error: Arc::new(Mutex::new(None)),
                handshake_response: None,
                at_resets_before_handshake: 0,
                at_reset_writes: 0,
                command_response: None,
                seboot_command_writes: 0,
                dtr: false,
                rts: false,
            }
        }

        fn with_handshake_response(mut self, response: Vec<u8>) -> Self {
            self.handshake_response = Some(response);
            self
        }

        fn with_at_resets_before_handshake(mut self, count: usize) -> Self {
            self.at_resets_before_handshake = count;
            self
        }

        fn with_max_read_size(mut self, max_read_size: usize) -> Self {
            self.max_read_size = max_read_size;
            self
        }

        fn with_command_response_after(mut self, writes: usize, response: Vec<u8>) -> Self {
            self.command_response = Some((writes, response));
            self
        }

        fn handshake_ack_frame() -> Vec<u8> {
            SebootAck::HANDSHAKE_ACK.to_vec()
        }

        fn captured_handshake_ack_frame() -> Vec<u8> {
            vec![
                0xEF, 0xBE, 0xAD, 0xDE, 0x0C, 0x00, 0xE1, 0x1E, 0x5A, 0xA5, 0xDA, 0xC7,
            ]
        }

        fn ack_frame(result: u8, status: u8) -> Vec<u8> {
            let mut frame = vec![
                0xEF, 0xBE, 0xAD, 0xDE, 0x0C, 0x00, 0xE1, 0x1E, result, status, 0x00, 0x00,
            ];
            let crc = crate::protocol::crc::crc16_xmodem(&frame[..SebootAck::FRAME_LEN - 2]);
            frame[SebootAck::FRAME_LEN - 2..].copy_from_slice(&crc.to_le_bytes());
            frame
        }

        fn fail_next_write(&self, kind: std::io::ErrorKind) {
            *self
                .next_write_error
                .lock()
                .unwrap() = Some(kind);
        }

        fn events(&self) -> Vec<MockEvent> {
            self.events
                .lock()
                .unwrap()
                .clone()
        }

        /// Add data to the read buffer (simulates receiving data from device).
        fn add_read_data(&self, data: &[u8]) {
            let mut buf = self
                .read_buffer
                .lock()
                .unwrap();
            buf.extend_from_slice(data);
        }

        /// Get data written to the port (simulates sending data to device).
        fn get_written_data(&self) -> Vec<u8> {
            let buf = self
                .write_buffer
                .lock()
                .unwrap();
            buf.clone()
        }

        /// Clear all buffers.
        fn clear(&self) {
            let mut read_buf = self
                .read_buffer
                .lock()
                .unwrap();
            let mut write_buf = self
                .write_buffer
                .lock()
                .unwrap();
            read_buf.clear();
            write_buf.clear();
        }
    }

    impl Port for MockPort {
        fn set_timeout(&mut self, timeout: Duration) -> Result<()> {
            self.events
                .lock()
                .unwrap()
                .push(MockEvent::SetTimeout(timeout));
            self.timeout = timeout;
            Ok(())
        }

        fn timeout(&self) -> Duration {
            self.timeout
        }

        fn set_baud_rate(&mut self, baud_rate: u32) -> Result<()> {
            self.events
                .lock()
                .unwrap()
                .push(MockEvent::SetBaud(baud_rate));
            self.baud_rate = baud_rate;
            Ok(())
        }

        fn baud_rate(&self) -> u32 {
            self.baud_rate
        }

        fn clear_buffers(&mut self) -> Result<()> {
            self.events
                .lock()
                .unwrap()
                .push(MockEvent::Clear);
            self.clear();
            Ok(())
        }

        fn name(&self) -> &str {
            &self.name
        }

        fn set_dtr(&mut self, level: bool) -> Result<()> {
            self.dtr = level;
            Ok(())
        }

        fn set_rts(&mut self, level: bool) -> Result<()> {
            self.rts = level;
            Ok(())
        }

        fn read_cts(&mut self) -> Result<bool> {
            Ok(true) // Assume CTS is asserted
        }

        fn read_dsr(&mut self) -> Result<bool> {
            Ok(true) // Assume DSR is asserted
        }

        fn close(&mut self) -> Result<()> {
            // Clear all buffers to simulate port closure
            self.clear();
            Ok(())
        }
    }

    impl Read for MockPort {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut read_buf = self
                .read_buffer
                .lock()
                .map_err(|e| std::io::Error::other(format!("mutex poisoned: {e}")))?;

            if read_buf.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no data available",
                ));
            }

            let to_read = std::cmp::min(buf.len(), read_buf.len()).min(self.max_read_size);
            buf[..to_read].copy_from_slice(&read_buf[..to_read]);
            read_buf.drain(..to_read);
            Ok(to_read)
        }
    }

    impl Write for MockPort {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.events
                .lock()
                .map_err(|e| std::io::Error::other(format!("mutex poisoned: {e}")))?
                .push(MockEvent::Write(buf.to_vec()));

            if let Some(kind) = self
                .next_write_error
                .lock()
                .map_err(|e| std::io::Error::other(format!("mutex poisoned: {e}")))?
                .take()
            {
                return Err(std::io::Error::new(kind, "scripted write failure"));
            }

            self.write_buffer
                .lock()
                .map_err(|e| std::io::Error::other(format!("mutex poisoned: {e}")))?
                .extend_from_slice(buf);

            if matches!(buf, b"AT+RST\r\n" | b"at+rst\r\n") {
                self.at_reset_writes += 1;
            }

            if buf.get(6) == Some(&(CommandType::Handshake as u8))
                && self.at_reset_writes >= self.at_resets_before_handshake
            {
                if let Some(response) = &self.handshake_response {
                    self.read_buffer
                        .lock()
                        .map_err(|e| std::io::Error::other(format!("mutex poisoned: {e}")))?
                        .extend_from_slice(response);
                }
            }
            if buf.starts_with(&[0xEF, 0xBE, 0xAD, 0xDE])
                && buf.get(6) != Some(&(CommandType::Handshake as u8))
            {
                self.seboot_command_writes += 1;
                if self
                    .command_response
                    .as_ref()
                    .is_some_and(|(writes, _)| self.seboot_command_writes >= *writes)
                {
                    let (_, response) = self
                        .command_response
                        .take()
                        .expect("command response must be present");
                    self.read_buffer
                        .lock()
                        .map_err(|e| std::io::Error::other(format!("mutex poisoned: {e}")))?
                        .extend_from_slice(&response);
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.events
                .lock()
                .map_err(|e| std::io::Error::other(format!("mutex poisoned: {e}")))?
                .push(MockEvent::Flush);
            Ok(())
        }
    }

    fn ymodem_receive_block(marker: u8, sequence: u8, block_size: usize, data: &[u8]) -> Vec<u8> {
        assert!(data.len() <= block_size);
        let mut payload = vec![0u8; block_size];
        payload[..data.len()].copy_from_slice(data);
        let crc = crate::protocol::crc::crc16_xmodem(&payload);
        let mut block = Vec::with_capacity(block_size + 5);
        block.extend_from_slice(&[marker, sequence, !sequence]);
        block.extend_from_slice(&payload);
        block.extend_from_slice(&crc.to_be_bytes());
        block
    }

    /// Test creating a Ws63Flasher with a mock port.
    #[test]
    fn test_flasher_new_with_mock_port() {
        let port = MockPort::new("/dev/ttyUSB0");
        let flasher = Ws63Flasher::with_cancel(port, 921600, CancelContext::none());

        assert_eq!(flasher.target_baud, 921600);
        assert!(!flasher.late_baud);
        assert!(
            flasher
                .at_reset
                .is_some()
        );
        assert_eq!(flasher.verbose, 0);
    }

    /// Test builder methods on Ws63Flasher.
    #[test]
    fn test_flasher_builder_methods() {
        let port = MockPort::new("/dev/ttyUSB0");
        let flasher = Ws63Flasher::with_cancel(port, 921600, CancelContext::none())
            .with_late_baud(true)
            .with_at_reset(false)
            .with_verbose(2);

        assert!(flasher.late_baud);
        assert!(
            flasher
                .at_reset
                .is_none()
        );
        assert_eq!(flasher.verbose, 2);
        assert_eq!(flasher.handshake_baud(), DEFAULT_BAUD);
    }

    #[test]
    fn test_connect_sends_one_at_reset_before_fragmented_handshake() {
        let mut response = b"AT+RST\r\nbooting...\r\n".to_vec();
        response.extend_from_slice(&MockPort::handshake_ack_frame());
        let port = MockPort::new("/dev/ttyUSB0").with_handshake_response(response);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        flasher
            .connect()
            .unwrap();

        let handshake = SebootFrame::handshake(DEFAULT_BAUD).build();
        let events = observer.events();
        assert_eq!(events[0], MockEvent::SetTimeout(HANDSHAKE_READ_TIMEOUT));
        assert_eq!(events[1], MockEvent::Clear);
        assert_eq!(events[2], MockEvent::Write(AT_RESET_COMMAND.to_vec()));
        assert_eq!(events[3], MockEvent::Flush);
        assert!(
            events
                .iter()
                .skip(4)
                .any(|event| event == &MockEvent::Write(handshake.clone()))
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event == &&MockEvent::Write(AT_RESET_COMMAND.to_vec()))
                .count(),
            1
        );
    }

    #[test]
    fn test_connect_retries_at_reset_when_first_command_is_missed() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let port = MockPort::new("/dev/ttyUSB0")
            .with_handshake_response(MockPort::handshake_ack_frame())
            .with_at_resets_before_handshake(2);
        let observer = port.clone();
        let checks = Arc::new(AtomicUsize::new(0));
        let cancel_checks = Arc::clone(&checks);
        let cancel =
            CancelContext::new(move || cancel_checks.fetch_add(1, Ordering::Relaxed) > 260);
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, cancel);

        flasher
            .connect()
            .expect("a later AT reset attempt should recover the handshake");

        let at_reset_count = observer
            .events()
            .iter()
            .filter(|event| event == &&MockEvent::Write(AT_RESET_COMMAND.to_vec()))
            .count();
        assert!(at_reset_count >= 2);
    }

    #[test]
    fn test_connect_preserves_ymodem_input_after_combined_handshake_read() {
        let mut response = b"boot noise".to_vec();
        response.extend_from_slice(&MockPort::handshake_ack_frame());
        response.push(b'C');
        let port = MockPort::new("/dev/ttyUSB0")
            .with_handshake_response(response)
            .with_max_read_size(256);
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        flasher
            .connect()
            .unwrap();

        assert_eq!(flasher.prefetched_ymodem_bytes, vec![b'C']);
    }

    #[test]
    fn test_connect_finds_success_after_failure_ack_in_same_read() {
        let mut response = MockPort::ack_frame(0x00, 0x37);
        response.extend_from_slice(&MockPort::handshake_ack_frame());
        response.push(b'C');
        let port = MockPort::new("/dev/ttyUSB0")
            .with_handshake_response(response)
            .with_max_read_size(256);
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none())
            .with_at_reset(false);

        flasher
            .connect()
            .expect("a later CRC-valid success ACK in the same read must be accepted");

        assert_eq!(flasher.prefetched_ymodem_bytes, vec![b'C']);
    }

    #[test]
    fn test_connect_accepts_captured_ack_with_nonzero_status_byte() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut response = MockPort::captured_handshake_ack_frame();
        response.push(b'C');
        let port = MockPort::new("/dev/ttyUSB0")
            .with_handshake_response(response)
            .with_max_read_size(256);
        let checks = Arc::new(AtomicUsize::new(0));
        let cancel_checks = Arc::clone(&checks);
        let cancel = CancelContext::new(move || cancel_checks.fetch_add(1, Ordering::Relaxed) > 40);
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, cancel).with_at_reset(false);

        flasher
            .connect()
            .expect("the captured success ACK with status 0xA5 should be accepted");
        assert_eq!(flasher.prefetched_ymodem_bytes, vec![b'C']);
    }

    #[test]
    fn test_connect_uses_short_read_timeout_and_restores_it() {
        let port = MockPort::new("/dev/ttyUSB0")
            .with_handshake_response(MockPort::handshake_ack_frame())
            .with_max_read_size(256);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none())
            .with_at_reset(false);

        flasher
            .connect()
            .unwrap();

        let events = observer.events();
        assert_eq!(
            events.first(),
            Some(&MockEvent::SetTimeout(Duration::from_millis(10)))
        );
        assert_eq!(
            events.last(),
            Some(&MockEvent::SetTimeout(Duration::from_secs(1)))
        );
    }

    #[test]
    fn test_connect_continues_when_at_reset_write_fails() {
        let port =
            MockPort::new("/dev/ttyUSB0").with_handshake_response(MockPort::handshake_ack_frame());
        port.fail_next_write(std::io::ErrorKind::BrokenPipe);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        flasher
            .connect()
            .unwrap();

        let handshake = SebootFrame::handshake(DEFAULT_BAUD).build();
        let events = observer.events();
        assert!(
            events
                .iter()
                .any(|event| event == &MockEvent::Write(AT_RESET_COMMAND.to_vec()))
        );
        assert!(
            events
                .iter()
                .any(|event| event == &MockEvent::Write(handshake.clone()))
        );
    }

    #[test]
    fn test_failed_at_reset_restores_default_baud_before_handshake() {
        let port =
            MockPort::new("/dev/ttyUSB0").with_handshake_response(MockPort::handshake_ack_frame());
        port.fail_next_write(std::io::ErrorKind::BrokenPipe);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none())
            .with_at_reset_profile(Some(AtResetProfile {
                command: "at+reset",
                baud_rate: 9_600,
            }));

        flasher
            .connect()
            .unwrap();

        let events = observer.events();
        let reset_write = events
            .iter()
            .position(|event| event == &MockEvent::Write(b"at+reset\r\n".to_vec()))
            .unwrap();
        let restored = events
            .iter()
            .position(|event| event == &MockEvent::SetBaud(DEFAULT_BAUD))
            .unwrap();
        let handshake = SebootFrame::handshake(DEFAULT_BAUD).build();
        let handshake_write = events
            .iter()
            .position(|event| matches!(event, MockEvent::Write(bytes) if bytes == &handshake))
            .unwrap();
        assert!(reset_write < restored && restored < handshake_write);
        assert_eq!(
            flasher
                .port
                .baud_rate(),
            DEFAULT_BAUD
        );
    }

    #[test]
    fn test_connect_propagates_interrupted_at_reset_write() {
        let port =
            MockPort::new("/dev/ttyUSB0").with_handshake_response(MockPort::handshake_ack_frame());
        port.fail_next_write(std::io::ErrorKind::Interrupted);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        let result = flasher.connect();

        assert!(matches!(
            result,
            Err(Error::Io(ref err)) if err.kind() == std::io::ErrorKind::Interrupted
        ));
        let handshake = SebootFrame::handshake(DEFAULT_BAUD).build();
        assert!(
            !observer
                .events()
                .iter()
                .any(|event| event == &MockEvent::Write(handshake.clone()))
        );
    }

    #[test]
    fn test_connect_can_disable_at_reset() {
        let port =
            MockPort::new("/dev/ttyUSB0").with_handshake_response(MockPort::handshake_ack_frame());
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none())
            .with_at_reset(false);

        flasher
            .connect()
            .unwrap();

        assert!(
            !observer
                .events()
                .iter()
                .any(|event| event == &MockEvent::Write(AT_RESET_COMMAND.to_vec()))
        );
    }

    #[test]
    fn test_normal_baud_is_declared_in_handshake() {
        let port = MockPort::new("/dev/ttyUSB0");
        let flasher = Ws63Flasher::with_cancel(port, 230400, CancelContext::none());

        assert_eq!(flasher.handshake_baud(), 230400);
    }

    /// Test MockPort read/write operations.
    #[test]
    fn test_mock_port_read_write() {
        let mut port = MockPort::new("/dev/ttyUSB0");

        // Add some data to read buffer
        port.add_read_data(&[0xDE, 0xAD, 0xBE, 0xEF]);

        // Write some data
        port.write_all(b"test")
            .unwrap();
        port.flush()
            .unwrap();

        // Verify written data
        let written = port.get_written_data();
        assert_eq!(written, b"test");

        // Read data - use read_exact to handle partial reads properly
        let mut buf = [0u8; 4];
        std::io::Read::read_exact(&mut port, &mut buf).unwrap();
        assert_eq!(&buf, &[0xDE, 0xAD, 0xBE, 0xEF]);
    }

    /// Test MockPort buffer operations.
    #[test]
    fn test_mock_port_buffers() {
        let mut port = MockPort::new("/dev/ttyUSB0");

        // Clear buffers
        port.clear();
        assert!(
            port.get_written_data()
                .is_empty()
        );

        // Write and add read data
        port.write_all(b"hello")
            .unwrap();
        port.add_read_data(&[1, 2, 3]);

        // Verify
        assert_eq!(port.get_written_data(), b"hello");

        let mut buf = [0u8; 3];
        std::io::Read::read_exact(&mut port, &mut buf).unwrap();
        assert_eq!(&buf, &[1, 2, 3]);

        // Clear and verify
        port.clear();
        assert!(
            port.get_written_data()
                .is_empty()
        );
    }

    /// Test MockPort pin control.
    #[test]
    fn test_mock_port_pin_control() {
        let mut port = MockPort::new("/dev/ttyUSB0");

        assert!(!port.dtr);
        assert!(!port.rts);

        port.set_dtr(true)
            .unwrap();
        port.set_rts(true)
            .unwrap();

        assert!(port.dtr);
        assert!(port.rts);
    }

    /// Test MockPort baud rate and timeout.
    #[test]
    fn test_mock_port_baud_timeout() {
        let mut port = MockPort::new("/dev/ttyUSB0");

        assert_eq!(port.baud_rate(), 115200);
        assert_eq!(port.timeout(), Duration::from_secs(1));

        port.set_baud_rate(921600)
            .unwrap();
        port.set_timeout(Duration::from_millis(500))
            .unwrap();

        assert_eq!(port.baud_rate(), 921600);
        assert_eq!(port.timeout(), Duration::from_millis(500));
    }

    /// Test MockPort name.
    #[test]
    fn test_mock_port_name() {
        let port = MockPort::new("/dev/ttyUSB1");
        assert_eq!(port.name(), "/dev/ttyUSB1");

        let port2 = MockPort::new("COM3");
        assert_eq!(port2.name(), "COM3");
    }

    /// Test creating flasher with mock port through
    /// ChipFamily::create_flasher_with_port.
    #[test]
    fn test_create_flasher_with_mock_port() {
        use crate::target::ChipFamily;

        let port = MockPort::new("/dev/ttyUSB0");
        let flasher = ChipFamily::Ws63.create_flasher_with_port(port, 921600, false, 0);

        assert!(flasher.is_ok());
        let flasher = flasher.unwrap();

        // Flasher should be usable (even though connect will fail without mock response
        // data)
        assert_eq!(flasher.connection_baud(), 115200); // DEFAULT_BAUD for handshake
        assert_eq!(flasher.target_baud(), Some(921600));
    }

    /// Test that Flasher trait object works correctly.
    #[test]
    fn test_flasher_trait_object() {
        use crate::target::Flasher;

        let port = MockPort::new("/dev/ttyUSB0");
        let flasher: Box<dyn Flasher> = Box::new(Ws63Flasher::with_cancel(
            port,
            921600,
            CancelContext::none(),
        ));

        assert_eq!(flasher.connection_baud(), 115200);
        assert_eq!(flasher.target_baud(), Some(921600));
    }

    /// Test multiple flasher instances with same mock port clone.
    #[test]
    fn test_multiple_flashers_same_port() {
        use crate::target::ChipFamily;

        let port = MockPort::new("/dev/ttyUSB0");
        let port_clone = port.clone();

        let flasher1 = ChipFamily::Ws63.create_flasher_with_port(port, 921600, false, 0);
        let flasher2 = ChipFamily::Ws63.create_flasher_with_port(port_clone, 115200, true, 1);

        assert!(flasher1.is_ok());
        assert!(flasher2.is_ok());

        let flasher1 = flasher1.unwrap();
        let flasher2 = flasher2.unwrap();

        assert_eq!(flasher1.target_baud(), Some(921600));
        assert_eq!(flasher2.target_baud(), Some(115200));
    }

    /// Test shared SEBOOT chip families can reuse the generic serial flasher.
    #[test]
    fn test_create_flasher_with_port_shared_seboot_chips() {
        use crate::target::ChipFamily;

        for (family, expected_at_command) in [
            (ChipFamily::Ws63, Some(b"at+rst\r\n".as_slice())),
            (ChipFamily::Bs2x, None),
        ] {
            let port = MockPort::new("/dev/ttyUSB0")
                .with_handshake_response(MockPort::handshake_ack_frame());
            let observer = port.clone();
            let mut flasher = family
                .create_flasher_with_port(port, DEFAULT_BAUD, false, 0)
                .unwrap();

            flasher
                .connect()
                .unwrap();

            let events = observer.events();
            let sent_at_reset = events
                .iter()
                .filter_map(|event| match event {
                    MockEvent::Write(bytes) => Some(bytes.as_slice()),
                    _ => None,
                })
                .find(|bytes| bytes.ends_with(b"\r\n"));
            assert_eq!(
                sent_at_reset, expected_at_command,
                "unexpected AT reset for {family}"
            );
        }

        let result = ChipFamily::Bs25.create_flasher_with_port(
            MockPort::new("/dev/ttyUSB0"),
            DEFAULT_BAUD,
            false,
            0,
        );
        assert!(matches!(result, Err(Error::Unsupported(_))));
    }

    #[test]
    fn test_exact_profile_at_reset_commands_and_bauds() {
        use crate::target::find_chip_profile;

        for (name, command, baud) in [
            ("ws63", b"at+rst\r\n".as_slice(), 115_200),
            ("hi2131", b"at+reset\r\n".as_slice(), 9_600),
            ("nb17", b"AT+NRB\r\n".as_slice(), 115_200),
            ("bs21", b"AT+REBOOT\r\n".as_slice(), 115_200),
        ] {
            let port = MockPort::new("/dev/ttyUSB0")
                .with_handshake_response(MockPort::handshake_ack_frame());
            let observer = port.clone();
            let profile = find_chip_profile(name).unwrap();
            let mut flasher = profile
                .create_flasher_with_port(port, DEFAULT_BAUD, false, 0)
                .unwrap();

            flasher
                .connect()
                .unwrap();

            let events = observer.events();
            assert!(
                events
                    .iter()
                    .any(|event| event == &MockEvent::Write(command.to_vec())),
                "{name} did not send its exact AT reset command"
            );
            if baud != DEFAULT_BAUD {
                assert!(events.contains(&MockEvent::SetBaud(baud)));
                assert!(events.contains(&MockEvent::SetBaud(DEFAULT_BAUD)));
            }
            assert_eq!(observer.baud_rate(), DEFAULT_BAUD);
        }
    }

    #[test]
    fn test_required_at_reset_without_profile_fails_before_io() {
        let port = MockPort::new("/dev/ttyUSB0");
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none())
            .with_at_reset_profile(None);
        let result = flasher.configure(FlashOptions {
            before_reset: ResetPolicy::Always,
            ..FlashOptions::default()
        });

        assert!(matches!(result, Err(Error::Unsupported(_))));
        assert!(
            observer
                .events()
                .is_empty()
        );
    }

    /// Test unsupported chip family still returns an error for generic ports.
    #[test]
    fn test_create_flasher_with_port_unsupported_chip() {
        use crate::target::ChipFamily;

        let port = MockPort::new("/dev/ttyUSB0");
        let result = ChipFamily::Generic.create_flasher_with_port(port, 115200, false, 0);

        assert!(result.is_err());
        // Verify error is the Unsupported variant
        assert!(matches!(result, Err(crate::error::Error::Unsupported(_))));
    }

    #[test]
    fn test_lower_fallback_baud_sequence() {
        assert_eq!(lower_fallback_baud(2_000_000), Some(921_600));
        assert_eq!(lower_fallback_baud(921_600), Some(460_800));
        assert_eq!(lower_fallback_baud(460_800), Some(230_400));
        assert_eq!(lower_fallback_baud(230_400), Some(115_200));
        assert_eq!(lower_fallback_baud(115_200), None);
    }

    #[test]
    fn test_download_retry_lowers_baud() {
        let mut port = MockPort::new("/dev/ttyUSB0");
        port.set_baud_rate(921_600)
            .unwrap();
        port.add_read_data(&SebootAck::HANDSHAKE_ACK);

        let mut flasher = Ws63Flasher::with_cancel(port, 921_600, CancelContext::none());
        flasher.active_baud = 921_600;

        let lowered = flasher
            .lower_baud_for_retry("app.bin", &Error::Ymodem("nak".into()))
            .unwrap();

        assert!(lowered);
        assert_eq!(flasher.active_baud, 460_800);
        assert_eq!(
            flasher
                .port
                .baud_rate(),
            460_800
        );
    }

    #[test]
    fn test_baud_switch_requires_valid_ack_before_local_change() {
        let port = MockPort::new("/dev/ttyUSB0");
        port.add_read_data(&SebootAck::HANDSHAKE_ACK);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        flasher
            .change_baud_rate(460_800)
            .unwrap();

        let events = observer.events();
        let command = SebootFrame::set_baud_rate(460_800).build();
        let write_index = events
            .iter()
            .position(|event| matches!(event, MockEvent::Write(bytes) if bytes == &command))
            .unwrap();
        let baud_index = events
            .iter()
            .position(|event| event == &MockEvent::SetBaud(460_800))
            .unwrap();
        assert!(write_index < baud_index);
    }

    #[test]
    fn test_empty_raw_write_plan_fails_before_loader_io() {
        let port = MockPort::new("/dev/ttyUSB0");
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        let result = flasher.write_bins(&[0xAA], &[]);

        assert!(matches!(result, Err(Error::InvalidFwpkg(_))));
        assert!(
            observer
                .events()
                .is_empty()
        );
    }

    #[test]
    fn test_fwpkg_crc_is_checked_by_default_and_can_be_explicitly_skipped() {
        let mut package_bytes = hisi_fwpkg::build_fwpkg(&[
            hisi_fwpkg::Partition::new("loaderboot", vec![0xAA], 0, PartitionType::Loader),
            hisi_fwpkg::Partition::new("app", vec![0x55], 0x0023_0000, PartitionType::Normal),
        ])
        .unwrap();
        package_bytes[4] ^= 0x01;
        let package = Fwpkg::from_bytes(package_bytes).unwrap();

        let port = MockPort::new("/dev/ttyUSB0");
        let observer = port.clone();
        let flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());
        assert!(matches!(
            flasher.plan_fwpkg(&package, None),
            Err(Error::InvalidFwpkg(message)) if message.contains("crc mismatch")
        ));
        assert!(
            observer
                .events()
                .is_empty()
        );

        let mut unchecked = Ws63Flasher::with_cancel(
            MockPort::new("/dev/ttyUSB0"),
            DEFAULT_BAUD,
            CancelContext::none(),
        );
        unchecked
            .configure(FlashOptions {
                verify_fwpkg_crc: false,
                ..FlashOptions::default()
            })
            .unwrap();
        assert_eq!(
            unchecked
                .plan_fwpkg(&package, None)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn test_fwpkg_descriptor_count_mutation_fails_before_loader_io() {
        let package_bytes = hisi_fwpkg::build_fwpkg(&[
            hisi_fwpkg::Partition::new("loaderboot", vec![0xAA], 0, PartitionType::Loader),
            hisi_fwpkg::Partition::new("app", vec![0x55], 0x0023_0000, PartitionType::Normal),
        ])
        .unwrap();
        let mut package = Fwpkg::from_bytes(package_bytes).unwrap();
        package
            .bins
            .pop();
        let port = MockPort::new("/dev/ttyUSB0");
        let observer = port.clone();
        let flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        assert!(matches!(
            flasher.plan_fwpkg(&package, None),
            Err(Error::InvalidFwpkg(message)) if message.contains("descriptor count changed")
        ));
        assert!(
            observer
                .events()
                .is_empty()
        );
    }

    #[test]
    fn test_invalid_readback_ranges_fail_before_loader_io() {
        for (address, size) in [(0, 0), (u32::MAX, 2)] {
            let port = MockPort::new("/dev/ttyUSB0");
            let observer = port.clone();
            let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());
            let mut output = Vec::new();

            let result = flasher.read_flash(&[0xAA], address, size, &mut output, |_, _, _| {});

            assert!(matches!(result, Err(Error::Config(_))));
            assert!(
                observer
                    .events()
                    .is_empty()
            );
            assert!(output.is_empty());
        }
    }

    #[test]
    fn test_read_flash_runs_loader_command_receive_and_restores_timeout() {
        use crate::protocol::ymodem::{SOH_BLOCK_SIZE, STX_BLOCK_SIZE, control};

        let expected = [0x10, 0x20, 0x30, 0x40];
        let expected_size = u32::try_from(expected.len()).expect("test payload fits in u32");
        let address = 0x0020_0000;
        let mut response = vec![
            control::C,
            control::ACK,
            control::ACK,
            control::ACK,
            control::C,
            control::ACK,
        ];
        response.extend_from_slice(&MockPort::handshake_ack_frame());
        response.extend_from_slice(&MockPort::handshake_ack_frame());
        response.extend_from_slice(&ymodem_receive_block(
            control::SOH,
            0,
            SOH_BLOCK_SIZE,
            b"readback.bin\0".as_slice(),
        ));
        response.extend_from_slice(&ymodem_receive_block(
            control::STX,
            1,
            STX_BLOCK_SIZE,
            &expected,
        ));
        response.push(control::EOT);
        response.extend_from_slice(&ymodem_receive_block(control::SOH, 0, SOH_BLOCK_SIZE, &[]));

        let port = MockPort::new("/dev/ttyUSB0");
        port.add_read_data(&response);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());
        let mut output = Vec::new();
        let mut progress = Vec::new();

        flasher
            .read_flash(
                &[0xAA],
                address,
                expected_size,
                &mut output,
                |_, current, total| progress.push((current, total)),
            )
            .expect("scripted readback session should complete");

        assert_eq!(output, expected);
        assert_eq!(progress.last(), Some(&(expected.len(), expected.len())));
        assert!(
            observer
                .events()
                .contains(&MockEvent::Write(
                    SebootFrame::upload_data(address, expected_size).build()
                ))
        );
        assert!(
            observer
                .events()
                .contains(&MockEvent::SetTimeout(Duration::from_millis(100)))
        );
        assert_eq!(observer.timeout(), Duration::from_secs(1));
        assert_eq!(
            observer
                .events()
                .last(),
            Some(&MockEvent::SetTimeout(Duration::from_secs(1)))
        );
    }

    #[test]
    fn test_is_interrupted_error_for_io_interrupted_and_message() {
        let e1 = Error::Io(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "operation interrupted",
        ));
        assert!(is_interrupted_error(&e1));

        let e2 = Error::Io(std::io::Error::other("Interrupted system call"));
        assert!(is_interrupted_error(&e2));
    }

    #[test]
    fn test_download_binary_interrupted_short_circuits_retry() {
        crate::test_set_interrupted(true);

        let port = MockPort::new("/dev/ttyUSB0");
        let cancel = crate::cancel_context_from_global();
        let mut flasher = Ws63Flasher::with_cancel(port, 921600, cancel);
        let mut progress_calls = 0usize;

        let result = flasher.download_binary(
            "app.bin",
            &[0x01, 0x02, 0x03],
            0x0023_0000,
            &mut |_, _, _| {
                progress_calls += 1;
            },
        );

        assert!(matches!(
            result,
            Err(Error::Io(ref io)) if io.kind() == std::io::ErrorKind::Interrupted
        ));
        assert_eq!(progress_calls, 0);
        assert!(
            flasher
                .port
                .get_written_data()
                .is_empty(),
            "Interrupted download should not send frames or enter retry loop"
        );

        crate::test_set_interrupted(false);
    }

    // =====================================================================
    // Regression tests for protocol fixes (CRC fix + flash protocol fix)
    // =====================================================================

    /// Regression: erase_size must be aligned to 0x1000 (4KB) boundary.
    ///
    /// The official fbb_burntool aligns erase_size to 0x1000:
    ///   `if (eraseSize % 0x1000 != 0) eraseSize = 0x1000 * (eraseSize / 0x1000
    /// + 1)`
    ///
    /// Previously hisiflash passed `len` directly as erase_size without
    /// alignment.
    #[test]
    fn test_erase_size_alignment_4k() {
        // Already aligned values should stay the same
        assert_eq!((0x1000u32 + 0xFFF) & !0xFFF, 0x1000);
        assert_eq!((0x2000u32 + 0xFFF) & !0xFFF, 0x2000);
        assert_eq!((0x10000u32 + 0xFFF) & !0xFFF, 0x10000);

        // Non-aligned values should be rounded up to next 4KB boundary
        assert_eq!((1u32 + 0xFFF) & !0xFFF, 0x1000);
        assert_eq!((0x1001u32 + 0xFFF) & !0xFFF, 0x2000);
        assert_eq!((0x2001u32 + 0xFFF) & !0xFFF, 0x3000);
        assert_eq!((0xFFFu32 + 0xFFF) & !0xFFF, 0x1000);

        // Typical firmware sizes from ws63-liteos-app_all.fwpkg
        // root_params_sign.bin: length = 0x8F4 (2292 bytes)
        assert_eq!((0x8F4u32 + 0xFFF) & !0xFFF, 0x1000);
        // root_params_sign_b.bin: similar
        assert_eq!((0x900u32 + 0xFFF) & !0xFFF, 0x1000);
        // A larger typical partition
        assert_eq!((0x12345u32 + 0xFFF) & !0xFFF, 0x13000);
    }

    /// Regression: wait_for_ack accepts a complete CRC-valid ACK amid noise.
    ///
    /// After LoaderBoot transfer and after each download command, the device
    /// sends a SEBOOT frame starting with 0xDEADBEEF (little-endian: EF BE AD
    /// DE). The complete ACK must be validated before it is accepted.
    #[test]
    fn test_wait_for_ack_finds_valid_ack() {
        let port = MockPort::new("/dev/ttyUSB0");

        // Simulate device response: some garbage then a valid ACK.
        let mut response = vec![0x00, 0x41, 0x42]; // garbage bytes
        response.extend_from_slice(&SebootAck::HANDSHAKE_ACK);
        port.add_read_data(&response);

        let mut flasher = Ws63Flasher::with_cancel(port, 921600, CancelContext::none());
        let result = flasher.wait_for_ack(Duration::from_millis(500));
        assert!(result.is_ok(), "wait_for_ack should accept a valid ACK");
    }

    /// Regression: wait_for_ack times out when no ACK is present.
    #[test]
    fn test_wait_for_ack_timeout_without_ack() {
        let port = MockPort::new("/dev/ttyUSB0");
        // No data in buffer -> should timeout
        let mut flasher = Ws63Flasher::with_cancel(port, 921600, CancelContext::none());
        let result = flasher.wait_for_ack(Duration::from_millis(100));
        assert!(result.is_err(), "wait_for_ack should timeout with no data");
    }

    /// Regression: wait_for_ack handles a partial magic prefix before an ACK.
    ///
    /// Tests the edge case where some bytes of the magic appear before the
    /// full magic sequence (e.g., 0xEF followed by garbage, then the real
    /// magic).
    #[test]
    fn test_wait_for_ack_partial_then_real() {
        let port = MockPort::new("/dev/ttyUSB0");

        // Partial magic (0xEF 0xBE) then non-magic, then real magic
        let mut response = Vec::new();
        response.extend_from_slice(&[0xEF, 0xBE, 0x00]); // partial match then break
        response.extend_from_slice(&SebootAck::HANDSHAKE_ACK);
        port.add_read_data(&response);

        let mut flasher = Ws63Flasher::with_cancel(port, 921600, CancelContext::none());
        let result = flasher.wait_for_ack(Duration::from_millis(500));
        assert!(result.is_ok(), "wait_for_ack should handle partial matches");
    }

    #[test]
    fn test_wait_for_ack_rejects_crc_valid_failure_immediately() {
        let port = MockPort::new("/dev/ttyUSB0");
        port.add_read_data(&MockPort::ack_frame(0x00, 0x37));
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        let result = flasher.wait_for_ack(Duration::from_millis(100));

        assert!(matches!(
            result,
            Err(Error::CommandRejected {
                result: 0x00,
                status: 0x37
            })
        ));
    }

    #[test]
    fn test_wait_for_ack_scans_new_chunk_before_trimming_noise() {
        let port = MockPort::new("/dev/ttyUSB0").with_max_read_size(64);
        let mut response = vec![0x11; 512];
        response.extend_from_slice(&MockPort::handshake_ack_frame());
        port.add_read_data(&response);
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        let result = flasher.wait_for_ack(Duration::from_millis(500));

        assert!(
            result.is_ok(),
            "ACK crossing the 512-byte noise bound was lost"
        );
    }

    #[test]
    fn test_read_only_command_retries_after_lost_ack() {
        let frame = SebootFrame::upload_data(0x0020_0000, 0x1000);
        let built = frame.build();
        let port = MockPort::new("/dev/ttyUSB0")
            .with_command_response_after(2, MockPort::handshake_ack_frame());
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        flasher
            .send_command_expect_ack_retrying(
                &frame,
                Duration::from_millis(100),
                Duration::from_millis(2),
            )
            .expect("the second read-only command attempt should receive the ACK");

        assert_eq!(
            observer
                .events()
                .iter()
                .filter(|event| event == &&MockEvent::Write(built.clone()))
                .count(),
            2
        );
    }

    #[test]
    fn test_download_does_not_retry_crc_valid_rejection() {
        let port = MockPort::new("/dev/ttyUSB0");
        port.add_read_data(&MockPort::ack_frame(0x00, 0x37));
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());
        let plan = ImageCommandPlan::Flash {
            address: 0x0020_0000,
            length: 1,
            erase_size: 0x1000,
            format: FlashFormat::Normal,
        };

        let result = flasher.download_planned("app.bin", &[0xA5], plan, &mut |_, _, _| {});

        assert!(matches!(
            result,
            Err(Error::CommandRejected {
                result: 0x00,
                status: 0x37
            })
        ));
        assert_eq!(
            observer
                .events()
                .iter()
                .filter(|event| matches!(event, MockEvent::Write(bytes) if bytes.get(6) == Some(&(CommandType::DownloadFlashImage as u8))))
                .count(),
            1
        );
    }

    #[test]
    fn test_irreversible_download_never_retries_after_command_issue() {
        let port = MockPort::new("/dev/ttyUSB0");
        let mut response = MockPort::handshake_ack_frame();
        response.extend_from_slice(&[b'C', crate::protocol::ymodem::control::CAN]);
        port.add_read_data(&response);
        let observer = port.clone();
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        let result = flasher.download_planned(
            "efuse.bin",
            &[0xA5],
            ImageCommandPlan::OtpEfuse { length: 1 },
            &mut |_, _, _| {},
        );

        assert!(matches!(
            result,
            Err(Error::Protocol(message)) if message.contains("state is unknown") && message.contains("not retrying")
        ));
        assert_eq!(
            observer
                .events()
                .iter()
                .filter(|event| matches!(event, MockEvent::Write(bytes) if bytes.get(6) == Some(&(CommandType::DownloadOtpEfuse as u8))))
                .count(),
            1
        );
    }

    #[test]
    fn test_wait_for_ack_never_accepts_bad_crc() {
        let port = MockPort::new("/dev/ttyUSB0");
        let mut corrupt = SebootAck::HANDSHAKE_ACK;
        corrupt[SebootAck::FRAME_LEN - 1] ^= 0xFF;
        port.add_read_data(&corrupt);
        let mut flasher = Ws63Flasher::with_cancel(port, DEFAULT_BAUD, CancelContext::none());

        let result = flasher.wait_for_ack(Duration::from_millis(20));

        assert!(matches!(result, Err(Error::Timeout(_))));
    }

    /// Regression: LoaderBoot must NOT send download command (0xD2).
    ///
    /// In the official fbb_burntool, `SendBurnCmd()` skips the download payload
    /// for LOADER type: `if (GetCurrentCmdType() != BurnCtrl::LOADER)`.
    /// ws63flash also only calls ymodem_xfer() directly after handshake for
    /// LoaderBoot.
    ///
    /// Previously hisiflash called download_binary() for LoaderBoot, which sent
    /// a 0xD2 download command frame. This caused the device to misinterpret
    /// the frame as data corruption.
    #[test]
    fn test_loaderboot_no_download_command() {
        let port = MockPort::new("/dev/ttyUSB0");

        // Simulate: device sends 'C' for YMODEM, then ACKs all blocks, then magic
        let response = vec![
            b'C', // YMODEM 'C' request
            0x06, // ACK for block 0 (file info)
            0x06, // ACK for data block
            0x06, // ACK for EOT
            0x06, // ACK for finish block
        ];
        port.add_read_data(&response);

        let mut flasher = Ws63Flasher::with_cancel(port, 921600, CancelContext::none());
        let result = flasher.transfer_loaderboot("test.bin", &[0xAA], &mut |_, _, _| {});

        // Transfer should succeed (or fail on mock port details, but NOT send 0xD2)
        // The key assertion: check that no download command frame was written
        let written = flasher
            .port
            .get_written_data();

        // Download command frame starts with magic + has cmd byte 0xD2
        // Scan the written data for 0xD2 command byte at the expected position
        // Frame format: [EF BE AD DE] [len_lo len_hi] [CMD] [SCMD] ...
        let has_download_cmd = written
            .windows(8)
            .any(|w| {
                w[0] == 0xEF
                    && w[1] == 0xBE
                    && w[2] == 0xAD
                    && w[3] == 0xDE
                    && w[6] == 0xD2
                    && w[7] == 0x2D
            });

        assert!(
            !has_download_cmd,
            "LoaderBoot transfer must NOT send download command (0xD2). Written data should only \
             contain YMODEM blocks, not SEBOOT command frames."
        );

        // Also verify that the YMODEM transfer actually wrote something
        assert!(
            !written.is_empty(),
            "YMODEM transfer should have written data for LoaderBoot"
        );

        // Verify the result succeeded
        assert!(
            result.is_ok(),
            "LoaderBoot transfer should succeed: {:?}",
            result.err()
        );
    }

    /// Regression: download_binary for normal partitions MUST send download
    /// command (0xD2).
    ///
    /// After LoaderBoot, all subsequent partitions require a download command
    /// with addr, len, and aligned erase_size before the YMODEM transfer.
    #[test]
    fn test_normal_partition_sends_download_command() {
        let port = MockPort::new("/dev/ttyUSB0");

        // Simulate: device sends magic ACK after download command, then 'C' for YMODEM
        let mut response = Vec::new();
        response.extend_from_slice(&SebootAck::HANDSHAKE_ACK);
        port.add_read_data(&response);

        let mut flasher = Ws63Flasher::with_cancel(port, 921600, CancelContext::none());
        let test_data = vec![0xBB; 100];
        // The transfer will fail because the mock does not provide a YMODEM
        // readiness byte, but we only care that the typed command was sent.
        let _result = flasher.try_download_binary(
            "test_partition.bin",
            &test_data,
            0x00800000,
            &mut |_, _, _| {},
        );

        let written = flasher
            .port
            .get_written_data();

        // Verify download command WAS sent
        let has_download_cmd = written
            .windows(8)
            .any(|w| {
                w[0] == 0xEF
                    && w[1] == 0xBE
                    && w[2] == 0xAD
                    && w[3] == 0xDE
                    && w[6] == 0xD2
                    && w[7] == 0x2D
            });

        assert!(
            has_download_cmd,
            "Normal partition download must send download command (0xD2). Written data should \
             contain a SEBOOT command frame."
        );
    }

    /// Regression: download command frame must contain properly aligned
    /// erase_size.
    ///
    /// Verifies the actual bytes written in the download command frame have
    /// the erase_size field aligned to 0x1000 (4KB).
    #[test]
    fn test_download_frame_erase_size_in_bytes() {
        // Test with a non-aligned length (100 bytes = 0x64)
        // Expected erase_size: (0x64 + 0xFFF) & !0xFFF = 0x1000
        let frame = SebootFrame::download_flash_image(
            0x00800000,
            100,
            (100 + 0xFFF) & !0xFFF,
            FlashFormat::Normal,
        );
        let data = frame.build();

        // Frame layout: Magic(4) + Len(2) + CMD(1) + SCMD(1) + addr(4) + len(4) +
        // erase_size(4) + const(2) + CRC(2) erase_size starts at offset 16
        let erase_size = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
        assert_eq!(
            erase_size, 0x1000,
            "erase_size for 100 bytes should be 0x1000 (4KB aligned), got 0x{erase_size:X}"
        );

        // Test with exactly 4KB
        let frame2 = SebootFrame::download_flash_image(
            0x00800000,
            0x1000,
            (0x1000u32 + 0xFFF) & !0xFFF,
            FlashFormat::Normal,
        );
        let data2 = frame2.build();
        let erase_size2 = u32::from_le_bytes([data2[16], data2[17], data2[18], data2[19]]);
        assert_eq!(
            erase_size2, 0x1000,
            "erase_size for exactly 4KB should remain 0x1000"
        );

        // Test with 4KB + 1
        let frame3 = SebootFrame::download_flash_image(
            0x00800000,
            0x1001,
            (0x1001u32 + 0xFFF) & !0xFFF,
            FlashFormat::Normal,
        );
        let data3 = frame3.build();
        let erase_size3 = u32::from_le_bytes([data3[16], data3[17], data3[18], data3[19]]);
        assert_eq!(
            erase_size3, 0x2000,
            "erase_size for 0x1001 bytes should be 0x2000 (next 4KB boundary)"
        );
    }
}
