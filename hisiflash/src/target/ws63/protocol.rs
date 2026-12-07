//! Backwards-compatible WS63 protocol facade.
//!
//! The canonical SEBOOT implementation lives in [`crate::protocol::seboot`].
//! This module keeps the pre-1.0 WS63 names available without maintaining a
//! second frame builder or a less strict response parser.

use crate::protocol::seboot::{CommandType, FlashFormat, SebootAck, SebootFrame, find_ack};

/// Frame magic number.
pub const FRAME_MAGIC: u32 = crate::protocol::seboot::FRAME_MAGIC;

/// Default initial baud rate for handshake.
pub const DEFAULT_BAUD: u32 = 115_200;

/// High-speed baud rate after handshake.
pub const HIGH_BAUD: u32 = 921_600;

/// Canonical first ten bytes of a successful handshake response.
///
/// Kept for source compatibility. Use [`SebootAck::HANDSHAKE_ACK`] when a
/// complete, CRC-valid frame is required.
pub const HANDSHAKE_ACK: [u8; 10] = [0xEF, 0xBE, 0xAD, 0xDE, 0x0C, 0x00, 0xE1, 0x1E, 0x5A, 0x00];

/// Total length of a WS63 handshake ACK frame, including CRC16.
pub const HANDSHAKE_ACK_FRAME_LEN: usize = SebootAck::FRAME_LEN;

/// Legacy WS63 command names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Command {
    /// Handshake command.
    Handshake = 0xF0,
    /// Set baud rate command.
    SetBaudRate = 0x5A,
    /// Download/erase command.
    Download = 0xD2,
    /// Reset command.
    Reset = 0x87,
}

impl Command {
    /// Get the command-complement byte used on the wire.
    pub fn swapped(self) -> u8 {
        !(self as u8)
    }

    const fn command_type(self) -> CommandType {
        match self {
            Self::Handshake => CommandType::Handshake,
            Self::SetBaudRate => CommandType::SetBaudRate,
            Self::Download => CommandType::DownloadFlashImage,
            Self::Reset => CommandType::Reset,
        }
    }
}

/// Compatibility wrapper around the canonical [`SebootFrame`].
#[derive(Debug)]
pub struct CommandFrame {
    command: Command,
    frame: SebootFrame,
}

impl CommandFrame {
    /// Create an empty frame for the legacy command name.
    pub fn new(command: Command) -> Self {
        Self {
            command,
            frame: SebootFrame::new(command.command_type()),
        }
    }

    /// Create a handshake frame.
    pub fn handshake(baud: u32) -> Self {
        Self {
            command: Command::Handshake,
            frame: SebootFrame::handshake(baud),
        }
    }

    /// Create a set-baud-rate frame.
    pub fn set_baud_rate(baud: u32) -> Self {
        Self {
            command: Command::SetBaudRate,
            frame: SebootFrame::set_baud_rate(baud),
        }
    }

    /// Create an ordinary flash download frame.
    pub fn download(addr: u32, len: u32, erase_size: u32) -> Self {
        Self {
            command: Command::Download,
            frame: SebootFrame::download_flash_image(addr, len, erase_size, FlashFormat::Normal),
        }
    }

    /// Create a whole-flash erase frame.
    pub fn erase_all() -> Self {
        Self {
            command: Command::Download,
            frame: SebootFrame::erase_all(),
        }
    }

    /// Create a reset frame.
    pub fn reset() -> Self {
        Self {
            command: Command::Reset,
            frame: SebootFrame::reset(),
        }
    }

    /// Build the complete CRC-protected frame.
    pub fn build(&self) -> Vec<u8> {
        self.frame
            .build()
    }

    /// Return the legacy command name.
    pub fn command(&self) -> Command {
        self.command
    }
}

/// Compatibility view of a strictly decoded SEBOOT ACK.
#[derive(Debug)]
pub struct ResponseFrame {
    /// Command byte from the response.
    pub cmd: u8,
    /// Complement byte from the response.
    pub scmd: u8,
    /// Result and status bytes.
    pub data: Vec<u8>,
}

impl ResponseFrame {
    /// Find and strictly decode a complete ACK in a noisy byte stream.
    ///
    /// Length, magic, command/complement, and CRC are all validated by the
    /// canonical parser. Malformed frames are never exposed as responses.
    pub fn parse(data: &[u8]) -> Option<Self> {
        let ack = find_ack(data)?.ack;
        Some(Self {
            cmd: ack.frame_type,
            scmd: !ack.frame_type,
            data: vec![ack.result, ack.error_code],
        })
    }

    /// Whether this is a successful handshake ACK.
    pub fn is_handshake_ack(&self) -> bool {
        self.cmd == CommandType::Ack as u8
            && self
                .data
                .first()
                == Some(&crate::protocol::seboot::ACK_SUCCESS)
    }

    /// Whether this response reports success.
    pub fn is_ack(&self) -> bool {
        self.data
            .first()
            == Some(&crate::protocol::seboot::ACK_SUCCESS)
    }
}

/// Find a complete CRC-valid successful handshake ACK.
#[cfg(test)]
pub(super) fn find_handshake_ack(data: &[u8]) -> Option<(usize, usize)> {
    crate::protocol::seboot::find_handshake_ack(data).map(|matched| (matched.start, matched.end))
}

/// Check whether the stream contains a complete CRC-valid successful ACK.
pub fn contains_handshake_ack(data: &[u8]) -> bool {
    crate::protocol::seboot::contains_handshake_ack(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatibility_builders_delegate_to_canonical_frames() {
        assert_eq!(
            CommandFrame::handshake(DEFAULT_BAUD).build(),
            SebootFrame::handshake(DEFAULT_BAUD).build()
        );
        assert_eq!(
            CommandFrame::download(0x800000, 0x123, 0x1000).build(),
            SebootFrame::download_flash_image(0x800000, 0x123, 0x1000, FlashFormat::Normal,)
                .build()
        );
        assert_eq!(CommandFrame::reset().build(), SebootFrame::reset().build());
    }

    #[test]
    fn response_parser_is_crc_strict_and_accepts_noise() {
        let mut stream = vec![0xAA, 0x55];
        stream.extend_from_slice(&SebootAck::HANDSHAKE_ACK);
        let response = ResponseFrame::parse(&stream).unwrap();
        assert!(response.is_ack());
        assert!(response.is_handshake_ack());

        let mut corrupt = SebootAck::HANDSHAKE_ACK;
        corrupt[HANDSHAKE_ACK_FRAME_LEN - 1] ^= 0x01;
        assert!(ResponseFrame::parse(&corrupt).is_none());
        assert!(!contains_handshake_ack(&corrupt));
    }

    #[test]
    fn compatibility_constants_and_commands_are_stable() {
        assert_eq!(FRAME_MAGIC, 0xDEAD_BEEF);
        assert_eq!(HIGH_BAUD, 921_600);
        assert_eq!(HANDSHAKE_ACK_FRAME_LEN, 12);
        assert_eq!(HANDSHAKE_ACK, SebootAck::HANDSHAKE_ACK[..10]);
        assert_eq!(Command::Handshake.swapped(), 0x0F);
        assert_eq!(Command::Download.swapped(), 0x2D);
    }

    #[test]
    fn find_handshake_ack_preserves_stream_offsets() {
        let mut stream = vec![1, 2, 3];
        stream.extend_from_slice(&SebootAck::HANDSHAKE_ACK);
        assert_eq!(find_handshake_ack(&stream), Some((3, 15)));
    }
}
