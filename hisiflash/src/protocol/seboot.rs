//! HiSilicon SEBOOT protocol commands and structures.
//!
//! This module implements the official HiSilicon SEBOOT protocol
//! based on the fbb_burntool source code. It supports:
//!
//! - WS63 series
//! - BS2X series (BS21, BS25, etc.)
//! - Other HiSilicon WiFi/BT chips
//!
//! ## Frame Format
//!
//! All SEBOOT commands use the same frame format:
//!
//! ```text
//! +------------+--------+------+-------+---------------+--------+
//! |   Magic    | Length | Type | ~Type |     Data      | CRC16  |
//! +------------+--------+------+-------+---------------+--------+
//! |   4 bytes  | 2 bytes| 1    | 1     |   variable    | 2 bytes|
//! +------------+--------+------+-------+---------------+--------+
//! | 0xDEADBEEF |  total | cmd  | ~cmd  |   payload     | CRC    |
//! +------------+--------+------+-------+---------------+--------+
//! ```

use {
    crate::{error::Error, protocol::crc::crc16_xmodem},
    byteorder::{LittleEndian, WriteBytesExt},
};

/// Frame magic number (0xDEADBEEF stored as little-endian).
pub const FRAME_MAGIC: u32 = 0xDEADBEEF;

/// Frame magic for FWPKG header (different byte order).
pub const FWPKG_MAGIC: u32 = 0xEFBEADDF;

/// ACK result code for success.
pub const ACK_SUCCESS: u8 = 0x5A;

/// A legacy failure result observed on some devices.
///
/// Any result other than [`ACK_SUCCESS`] must be treated as failure; callers
/// must not assume `0x00` is the only rejection value.
#[deprecated(note = "treat every ACK result other than ACK_SUCCESS as failure")]
pub const ACK_FAILURE: u8 = 0x00;

/// The target storage format carried by a flash-image download command.
///
/// These values are part of the SEBOOT wire protocol. In particular, ROM is
/// encoded as `2` (not as a boolean flag) and eMMC is encoded as `3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FlashFormat {
    /// Ordinary SPI/NOR flash image.
    Normal = 0,
    /// ROM image.
    Rom = 2,
    /// eMMC image.
    Emmc = 3,
}

/// Mode flag carried by the dedicated NV/KV download command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum NvFlag {
    /// Normal NV update.
    Normal = 0,
    /// Whole-flash erase mode.
    EraseAll = 1,
    /// Maintenance NV update.
    Maintenance = 2,
}

/// SEBOOT command types (frame type field).
///
/// These are the official command codes from HiSilicon's BurnTool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CommandType {
    /// Handshake/connection establishment (0xF0).
    Handshake = 0xF0,

    /// ACK frame type (response from device, 0xE1).
    Ack = 0xE1,

    /// Download flash image (0xD2).
    DownloadFlashImage = 0xD2,

    /// Download OTP/eFuse (0xC3).
    DownloadOtpEfuse = 0xC3,

    /// Upload data from flash (0xB4).
    UploadData = 0xB4,

    /// Read OTP/eFuse (0xA5).
    ReadOtpEfuse = 0xA5,

    /// Flash lock (0x96).
    FlashLock = 0x96,

    /// Reset device (0x87).
    Reset = 0x87,

    /// Download factory bin (0x78).
    DownloadFactoryBin = 0x78,

    /// Download version info (0x69).
    DownloadVersion = 0x69,

    /// Set baud rate (0x5A).
    SetBaudRate = 0x5A,

    /// Download NV data (0x4B).
    DownloadNv = 0x4B,

    /// Switch to DFU mode (0x1E).
    SwitchDfu = 0x1E,
}

impl CommandType {
    /// Get the reversed/complement frame type byte (~cmd).
    pub fn reversed(self) -> u8 {
        !(self as u8)
    }

    /// Get the swapped nibble version (for some commands).
    /// SCMD = (CMD << 4) | (CMD >> 4)
    pub fn swapped(self) -> u8 {
        let cmd = self as u8;
        cmd.rotate_right(4)
    }
}

/// Image/partition types supported by HiSilicon chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ImageType {
    /// Boot loader (first stage).
    Loader = 0,
    /// Normal firmware partition.
    Normal = 1,
    /// Key-Value NV storage.
    KvNv = 2,
    /// eFuse data.
    Efuse = 3,
    /// OTP data.
    Otp = 4,
    /// Flash boot (second stage loader).
    FlashBoot = 5,
    /// Factory calibration data.
    Factory = 6,
    /// Version information.
    Version = 7,
    /// Security partition A.
    SecurityA = 8,
    /// Security partition B.
    SecurityB = 9,
    /// Security partition C.
    SecurityC = 10,
    /// Protocol partition A.
    ProtocolA = 11,
    /// Application partition A.
    AppsA = 12,
    /// Radio configuration.
    RadioConfig = 13,
    /// ROM image.
    Rom = 14,
    /// eMMC image.
    Emmc = 15,
    /// Database.
    Database = 16,
    /// FlashBoot 3892.
    FlashBoot3892 = 17,
}

impl TryFrom<u32> for ImageType {
    type Error = Error;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Loader),
            1 => Ok(Self::Normal),
            2 => Ok(Self::KvNv),
            3 => Ok(Self::Efuse),
            4 => Ok(Self::Otp),
            5 => Ok(Self::FlashBoot),
            6 => Ok(Self::Factory),
            7 => Ok(Self::Version),
            8 => Ok(Self::SecurityA),
            9 => Ok(Self::SecurityB),
            10 => Ok(Self::SecurityC),
            11 => Ok(Self::ProtocolA),
            12 => Ok(Self::AppsA),
            13 => Ok(Self::RadioConfig),
            14 => Ok(Self::Rom),
            15 => Ok(Self::Emmc),
            16 => Ok(Self::Database),
            17 => Ok(Self::FlashBoot3892),
            _ => Err(Error::Unsupported(format!(
                "unknown SEBOOT image type {value}"
            ))),
        }
    }
}

/// SEBOOT command frame builder.
///
/// Builds frames according to the official HiSilicon SEBOOT protocol.
#[derive(Debug)]
pub struct SebootFrame {
    frame_type: CommandType,
    data: Vec<u8>,
}

impl SebootFrame {
    /// Create a new frame with the given command type.
    pub fn new(frame_type: CommandType) -> Self {
        Self {
            frame_type,
            data: Vec::new(),
        }
    }

    /// Build handshake frame.
    ///
    /// Frame structure (18 bytes total):
    /// - Magic: 4 bytes (0xDEADBEEF)
    /// - Length: 2 bytes (0x0012 = 18)
    /// - Type: 1 byte (0xF0)
    /// - ~Type: 1 byte (0x0F)
    /// - BaudRate: 4 bytes
    /// - DataBits: 1 byte
    /// - StopBits: 1 byte
    /// - Parity: 1 byte
    /// - FlowCtrl: 1 byte
    /// - CRC16: 2 bytes
    pub fn handshake(baud_rate: u32) -> Self {
        let mut frame = Self::new(CommandType::Handshake);
        // Writing to Vec<u8> with byteorder never fails - Vec will grow as needed
        frame
            .data
            .write_u32::<LittleEndian>(baud_rate)
            .expect("Vec<u8> write cannot fail");
        frame
            .data
            .push(8); // DataBits = 8
        frame
            .data
            .push(1); // StopBits = 1
        frame
            .data
            .push(0); // Parity = None
        frame
            .data
            .push(0); // FlowCtrl = None
        frame
    }

    /// Build set baud rate frame.
    pub fn set_baud_rate(baud_rate: u32) -> Self {
        let mut frame = Self::new(CommandType::SetBaudRate);
        // Writing to Vec<u8> with byteorder never fails - Vec will grow as needed
        frame
            .data
            .write_u32::<LittleEndian>(baud_rate)
            .expect("Vec<u8> write cannot fail");
        // Magic constant for baud rate change command
        frame
            .data
            .write_u32::<LittleEndian>(0x0108)
            .expect("Vec<u8> write cannot fail");
        frame
    }

    /// Build download flash image frame.
    ///
    /// Frame structure (24 bytes total):
    /// - Magic: 4 bytes
    /// - Length: 2 bytes (0x0018 = 24)
    /// - Type: 1 byte (0xD2)
    /// - ~Type: 1 byte (0x2D)
    /// - FileAddr: 4 bytes (flash address)
    /// - FileLen: 4 bytes (data length)
    /// - EraseSize: 4 bytes (size to erase, 0xFFFFFFFF for full)
    /// - Formal: 1 byte (0x00 for normal)
    /// - ~Formal: 1 byte (0xFF)
    /// - CRC16: 2 bytes
    pub fn download_flash_image(addr: u32, len: u32, erase_size: u32, format: FlashFormat) -> Self {
        let mut frame = Self::new(CommandType::DownloadFlashImage);
        // Writing to Vec<u8> with byteorder never fails - Vec will grow as needed
        frame
            .data
            .write_u32::<LittleEndian>(addr)
            .expect("Vec<u8> write cannot fail");
        frame
            .data
            .write_u32::<LittleEndian>(len)
            .expect("Vec<u8> write cannot fail");
        frame
            .data
            .write_u32::<LittleEndian>(erase_size)
            .expect("Vec<u8> write cannot fail");
        let formal = format as u8;
        frame
            .data
            .push(formal);
        frame
            .data
            .push(!formal);
        frame
    }

    /// Build download factory bin frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn download_factory_bin(addr: u32, len: u32, erase_size: u32) -> Self {
        let mut frame = Self::new(CommandType::DownloadFactoryBin);
        frame
            .data
            .write_u32::<LittleEndian>(addr)
            .unwrap();
        frame
            .data
            .write_u32::<LittleEndian>(len)
            .unwrap();
        frame
            .data
            .write_u32::<LittleEndian>(erase_size)
            .unwrap();
        frame
            .data
            .push(0x00); // formal
        frame
            .data
            .push(0xFF); // ~formal
        frame
    }

    /// Build download NV frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn download_nv(addr: u32, len: u32, erase_size: u32, flag: NvFlag) -> Self {
        let mut frame = Self::new(CommandType::DownloadNv);
        frame
            .data
            .write_u32::<LittleEndian>(addr)
            .unwrap();
        frame
            .data
            .write_u32::<LittleEndian>(len)
            .unwrap();
        frame
            .data
            .write_u32::<LittleEndian>(erase_size)
            .unwrap();
        frame
            .data
            .write_u16::<LittleEndian>(0)
            .unwrap(); // encItemCnt
        frame
            .data
            .write_u16::<LittleEndian>(flag as u16)
            .unwrap(); // flag
        frame
    }

    /// Build download OTP/eFuse frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn download_otp_efuse(len: u32) -> Self {
        let mut frame = Self::new(CommandType::DownloadOtpEfuse);
        frame
            .data
            .write_u32::<LittleEndian>(len)
            .unwrap();
        frame
    }

    /// Build download version frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn download_version(len: u32) -> Self {
        let mut frame = Self::new(CommandType::DownloadVersion);
        frame
            .data
            .write_u32::<LittleEndian>(len)
            .unwrap();
        frame
    }

    /// Build upload data frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn upload_data(addr: u32, len: u32) -> Self {
        let mut frame = Self::new(CommandType::UploadData);
        frame
            .data
            .write_u32::<LittleEndian>(len)
            .unwrap();
        frame
            .data
            .write_u32::<LittleEndian>(addr)
            .unwrap();
        frame
    }

    /// Build read OTP/eFuse frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn read_otp_efuse(start_bit: u16, bit_width: u16) -> Self {
        let mut frame = Self::new(CommandType::ReadOtpEfuse);
        frame
            .data
            .write_u16::<LittleEndian>(start_bit)
            .unwrap();
        frame
            .data
            .write_u16::<LittleEndian>(bit_width)
            .unwrap();
        frame
    }

    /// Build flash lock frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn flash_lock(param: u16) -> Self {
        let mut frame = Self::new(CommandType::FlashLock);
        frame
            .data
            .write_u16::<LittleEndian>(param)
            .unwrap();
        frame
    }

    /// Build reset frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn reset() -> Self {
        let mut frame = Self::new(CommandType::Reset);
        frame
            .data
            .write_u16::<LittleEndian>(0)
            .unwrap();
        frame
    }

    /// Build switch to DFU mode frame.
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn switch_dfu() -> Self {
        let mut frame = Self::new(CommandType::SwitchDfu);
        frame
            .data
            .write_u16::<LittleEndian>(0)
            .unwrap();
        frame
    }

    /// Build erase all flash frame.
    pub fn erase_all() -> Self {
        Self::download_flash_image(0, 0, 0xFFFFFFFF, FlashFormat::Normal)
    }

    /// Build the complete frame data.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::unwrap_used)] // Writing to Vec<u8> cannot fail
    pub fn build(&self) -> Vec<u8> {
        // Total length = Magic(4) + Len(2) + Type(1) + ~Type(1) + Data + CRC(2)
        let total_len = 10
            + self
                .data
                .len();
        let mut buf = Vec::with_capacity(total_len);

        // Magic (little-endian)
        buf.write_u32::<LittleEndian>(FRAME_MAGIC)
            .unwrap();

        // Length (includes everything) - safe cast, frame size < 64KB
        buf.write_u16::<LittleEndian>(total_len as u16)
            .unwrap();

        // Frame type and its complement
        buf.push(self.frame_type as u8);
        buf.push(
            self.frame_type
                .reversed(),
        );

        // Data payload
        buf.extend_from_slice(&self.data);

        // CRC16 (calculated over everything before CRC)
        let crc = crc16_xmodem(&buf);
        buf.write_u16::<LittleEndian>(crc)
            .unwrap();

        buf
    }

    /// Get the command type.
    pub fn command_type(&self) -> CommandType {
        self.frame_type
    }
}

/// A successfully decoded SEBOOT ACK frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SebootAck {
    /// Frame type from response.
    pub frame_type: u8,
    /// Result code (0x5A = success).
    pub result: u8,
    /// Device status on success, or error detail on failure.
    ///
    /// Some ROM revisions return `0xA5` here even when `result` reports
    /// success, so this byte must not independently determine success.
    pub error_code: u8,
}

impl SebootAck {
    /// Exact ACK frame length.
    pub const FRAME_LEN: usize = 12;

    /// Minimum ACK frame length retained for source compatibility.
    pub const MIN_LEN: usize = Self::FRAME_LEN;

    /// Expected ACK frame for handshake success.
    pub const HANDSHAKE_ACK: [u8; 12] = [
        0xEF, 0xBE, 0xAD, 0xDE, // Magic (little-endian)
        0x0C, 0x00, // Length = 12
        0xE1, 0x1E, // Type = 0xE1 (ACK), ~Type = 0x1E
        0x5A, 0x00, // Result = 0x5A (success), ErrorCode = 0
        0x95, 0x22, // CRC16/XMODEM over the first ten bytes
    ];

    /// Decode one exact ACK frame and validate all structural fields and CRC.
    pub fn decode(frame: &[u8]) -> std::result::Result<Self, AckDecodeError> {
        if frame.len() != Self::FRAME_LEN {
            return Err(AckDecodeError::InvalidLength {
                actual: frame.len(),
            });
        }

        let magic = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
        if magic != FRAME_MAGIC {
            return Err(AckDecodeError::InvalidMagic { actual: magic });
        }

        let declared_length = u16::from_le_bytes([frame[4], frame[5]]);
        if usize::from(declared_length) != Self::FRAME_LEN {
            return Err(AckDecodeError::InvalidDeclaredLength {
                actual: declared_length,
            });
        }

        let frame_type = frame[6];
        if frame_type != CommandType::Ack as u8 {
            return Err(AckDecodeError::InvalidFrameType { actual: frame_type });
        }

        let complement = frame[7];
        let expected_complement = !frame_type;
        if complement != expected_complement {
            return Err(AckDecodeError::InvalidComplement {
                actual: complement,
                expected: expected_complement,
            });
        }

        let expected_crc = crc16_xmodem(&frame[..Self::FRAME_LEN - 2]);
        let actual_crc =
            u16::from_le_bytes([frame[Self::FRAME_LEN - 2], frame[Self::FRAME_LEN - 1]]);
        if actual_crc != expected_crc {
            return Err(AckDecodeError::CrcMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }

        Ok(Self {
            frame_type,
            result: frame[8],
            error_code: frame[9],
        })
    }

    /// Scan noisy input for the first complete, structurally valid ACK frame.
    ///
    /// Invalid frames are not accepted as ACKs. Callers processing a stream
    /// should retain the final `FRAME_LEN - 1` bytes between reads so a split
    /// frame can be completed by the next chunk.
    pub fn parse(data: &[u8]) -> Option<Self> {
        find_ack(data).map(|matched| matched.ack)
    }

    /// Check if this is a successful response.
    pub fn is_success(&self) -> bool {
        self.result == ACK_SUCCESS
    }

    /// Check if this is a handshake ACK.
    pub fn is_handshake_ack(&self) -> bool {
        self.frame_type == CommandType::Ack as u8 && self.is_success()
    }
}

/// Failure encountered while decoding a SEBOOT ACK frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckDecodeError {
    /// Input was not exactly one ACK frame long.
    InvalidLength {
        /// Actual input length.
        actual: usize,
    },
    /// The frame magic was not `0xDEADBEEF`.
    InvalidMagic {
        /// Actual magic value.
        actual: u32,
    },
    /// The frame's declared length was not twelve bytes.
    InvalidDeclaredLength {
        /// Actual declared length.
        actual: u16,
    },
    /// The frame type was not the SEBOOT ACK type (`0xE1`).
    InvalidFrameType {
        /// Actual frame type.
        actual: u8,
    },
    /// The command complement byte did not match the frame type.
    InvalidComplement {
        /// Actual complement byte.
        actual: u8,
        /// Expected complement byte.
        expected: u8,
    },
    /// The trailing CRC did not match the frame contents.
    CrcMismatch {
        /// Expected CRC calculated from the frame.
        expected: u16,
        /// CRC received on the wire.
        actual: u16,
    },
}

impl std::fmt::Display for AckDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidLength { actual } => {
                write!(
                    f,
                    "invalid ACK length {actual}; expected {}",
                    SebootAck::FRAME_LEN
                )
            },
            Self::InvalidMagic { actual } => write!(f, "invalid ACK magic 0x{actual:08X}"),
            Self::InvalidDeclaredLength { actual } => {
                write!(f, "invalid ACK declared length {actual}")
            },
            Self::InvalidFrameType { actual } => {
                write!(f, "invalid ACK frame type 0x{actual:02X}")
            },
            Self::InvalidComplement { actual, expected } => write!(
                f,
                "invalid ACK complement 0x{actual:02X}; expected 0x{expected:02X}"
            ),
            Self::CrcMismatch { expected, actual } => write!(
                f,
                "ACK CRC mismatch: expected 0x{expected:04X}, got 0x{actual:04X}"
            ),
        }
    }
}

impl std::error::Error for AckDecodeError {}

/// Location and contents of a valid ACK found in a byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AckMatch {
    /// Byte offset where the ACK starts.
    pub start: usize,
    /// Byte offset immediately after the ACK.
    pub end: usize,
    /// Decoded ACK contents.
    pub ack: SebootAck,
}

/// Scan noisy input for the first CRC-valid SEBOOT ACK, including failure ACKs.
pub fn find_ack(data: &[u8]) -> Option<AckMatch> {
    if data.len() < SebootAck::FRAME_LEN {
        return None;
    }

    (0..=data.len() - SebootAck::FRAME_LEN).find_map(|start| {
        let end = start + SebootAck::FRAME_LEN;
        SebootAck::decode(&data[start..end])
            .ok()
            .map(|ack| AckMatch { start, end, ack })
    })
}

/// Scan noisy input for the first complete, CRC-valid handshake success ACK.
///
/// Valid failure ACKs are skipped so a later success ACK in the same buffered
/// stream can still be found.
pub fn find_handshake_ack(data: &[u8]) -> Option<AckMatch> {
    let mut offset = 0;
    while let Some(matched) = find_ack(&data[offset..]) {
        let adjusted = AckMatch {
            start: offset + matched.start,
            end: offset + matched.end,
            ack: matched.ack,
        };
        if adjusted
            .ack
            .is_handshake_ack()
        {
            return Some(adjusted);
        }
        offset = adjusted.end;
    }
    None
}

/// Check if data contains a complete, CRC-valid handshake success ACK.
pub fn contains_handshake_ack(data: &[u8]) -> bool {
    find_handshake_ack(data).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ack_frame(result: u8, status: u8) -> [u8; SebootAck::FRAME_LEN] {
        let mut frame = [
            0xEF, 0xBE, 0xAD, 0xDE, 0x0C, 0x00, 0xE1, 0x1E, result, status, 0x00, 0x00,
        ];
        let crc = crc16_xmodem(&frame[..SebootAck::FRAME_LEN - 2]);
        frame[SebootAck::FRAME_LEN - 2..].copy_from_slice(&crc.to_le_bytes());
        frame
    }

    #[test]
    fn test_command_type_reversed() {
        assert_eq!(CommandType::Handshake.reversed(), 0x0F);
        assert_eq!(CommandType::DownloadFlashImage.reversed(), 0x2D);
        assert_eq!(CommandType::Reset.reversed(), 0x78);
    }

    #[test]
    fn test_command_type_swapped() {
        assert_eq!(CommandType::Handshake.swapped(), 0x0F);
        assert_eq!(CommandType::Ack.swapped(), 0x1E);
        assert_eq!(CommandType::SetBaudRate.swapped(), 0xA5);
        assert_eq!(CommandType::Reset.swapped(), 0x78);
    }

    #[test]
    fn test_command_type_reversed_is_bitwise_not() {
        let cmds = [
            CommandType::Handshake,
            CommandType::Ack,
            CommandType::DownloadFlashImage,
            CommandType::Reset,
            CommandType::SetBaudRate,
        ];
        for cmd in cmds {
            assert_eq!(cmd.reversed(), !(cmd as u8));
        }
    }

    #[test]
    fn test_handshake_frame_length() {
        let frame = SebootFrame::handshake(115200);
        let data = frame.build();
        // Handshake frame should be 18 bytes
        assert_eq!(data.len(), 18);
        // Check magic
        assert_eq!(&data[0..4], &[0xEF, 0xBE, 0xAD, 0xDE]);
        // Check length field
        assert_eq!(&data[4..6], &[0x12, 0x00]); // 18 in little-endian
        // Check frame type
        assert_eq!(data[6], 0xF0);
        assert_eq!(data[7], 0x0F);
    }

    #[test]
    fn test_handshake_frame_baud_rate() {
        let frame = SebootFrame::handshake(921600);
        let data = frame.build();
        // Baud rate at offset 8 (after magic+length+type+~type)
        let baud = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
        assert_eq!(baud, 921600);
        // DataBits=8, StopBits=1, Parity=None, FlowCtrl=None
        assert_eq!(data[12], 8);
        assert_eq!(data[13], 1);
        assert_eq!(data[14], 0);
        assert_eq!(data[15], 0);
    }

    #[test]
    fn test_download_flash_image_frame() {
        let frame =
            SebootFrame::download_flash_image(0x00800000, 0x1000, 0x1000, FlashFormat::Normal);
        let data = frame.build();
        // Download flash image frame should be 24 bytes
        assert_eq!(data.len(), 24);
        // Check frame type
        assert_eq!(data[6], 0xD2);
        assert_eq!(data[7], 0x2D);
    }

    #[test]
    fn test_download_flash_image_rom_flag() {
        let frame_rom = SebootFrame::download_flash_image(0, 0, 0, FlashFormat::Rom);
        let data = frame_rom.build();
        // The SEBOOT wire value for ROM is 2.
        assert_eq!(data[20], 2);
        assert_eq!(data[21], 0xFD); // !2

        let frame_normal = SebootFrame::download_flash_image(0, 0, 0, FlashFormat::Normal);
        let data = frame_normal.build();
        assert_eq!(data[20], 0);
        assert_eq!(data[21], 0xFF); // !0

        let frame_emmc = SebootFrame::download_flash_image(0, 0, 0, FlashFormat::Emmc);
        let data = frame_emmc.build();
        assert_eq!(data[20], 3);
        assert_eq!(data[21], 0xFC); // !3
    }

    #[test]
    fn test_erase_all_frame() {
        let frame = SebootFrame::erase_all();
        let data = frame.build();
        // Check erase_size is 0xFFFFFFFF
        assert_eq!(&data[16..20], &[0xFF, 0xFF, 0xFF, 0xFF]);
        // addr and len should be 0
        let addr = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
        let len = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
        assert_eq!(addr, 0);
        assert_eq!(len, 0);
    }

    #[test]
    fn test_reset_frame() {
        let frame = SebootFrame::reset();
        let data = frame.build();
        // Reset frame should be 12 bytes
        assert_eq!(data.len(), 12);
        assert_eq!(data[6], 0x87);
        assert_eq!(data[7], 0x78);
    }

    #[test]
    fn test_set_baud_rate_frame() {
        let frame = SebootFrame::set_baud_rate(921600);
        let data = frame.build();
        assert_eq!(data[6], CommandType::SetBaudRate as u8);
        assert_eq!(data[7], CommandType::SetBaudRate.reversed());
        let baud = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
        assert_eq!(baud, 921600);
    }

    #[test]
    fn test_switch_dfu_frame() {
        let frame = SebootFrame::switch_dfu();
        let data = frame.build();
        assert_eq!(data[6], CommandType::SwitchDfu as u8);
    }

    #[test]
    fn test_flash_lock_frame() {
        let frame = SebootFrame::flash_lock(0x1234);
        let data = frame.build();
        assert_eq!(data[6], CommandType::FlashLock as u8);
        let param = u16::from_le_bytes([data[8], data[9]]);
        assert_eq!(param, 0x1234);
    }

    #[test]
    fn test_upload_data_frame() {
        let frame = SebootFrame::upload_data(0x800000, 0x100);
        let data = frame.build();
        assert_eq!(data[6], CommandType::UploadData as u8);
    }

    #[test]
    fn test_read_otp_efuse_frame() {
        let frame = SebootFrame::read_otp_efuse(0x10, 0x20);
        let data = frame.build();
        assert_eq!(data[6], CommandType::ReadOtpEfuse as u8);
        let start = u16::from_le_bytes([data[8], data[9]]);
        let width = u16::from_le_bytes([data[10], data[11]]);
        assert_eq!(start, 0x10);
        assert_eq!(width, 0x20);
    }

    #[test]
    fn test_download_nv_frame() {
        let frame = SebootFrame::download_nv(0x1000, 0x200, 0x400, NvFlag::EraseAll);
        let data = frame.build();
        assert_eq!(data[6], CommandType::DownloadNv as u8);
        assert_eq!(data.len(), 26);
        assert_eq!(u16::from_le_bytes([data[22], data[23]]), 1);

        let maintenance =
            SebootFrame::download_nv(0x1000, 0x200, 0x400, NvFlag::Maintenance).build();
        assert_eq!(u16::from_le_bytes([maintenance[22], maintenance[23]]), 2);
    }

    #[test]
    fn test_download_version_frame() {
        let frame = SebootFrame::download_version(0x100);
        let data = frame.build();
        assert_eq!(data[6], CommandType::DownloadVersion as u8);
    }

    #[test]
    fn test_frame_command_type_getter() {
        let frame = SebootFrame::handshake(115200);
        assert_eq!(frame.command_type(), CommandType::Handshake);

        let frame = SebootFrame::reset();
        assert_eq!(frame.command_type(), CommandType::Reset);
    }

    #[test]
    fn test_frame_crc_is_appended() {
        let frame = SebootFrame::handshake(115200);
        let data = frame.build();
        // Verify CRC matches recalculated value
        let crc_data = &data[..data.len() - 2];
        let expected_crc = crate::protocol::crc::crc16_xmodem(crc_data);
        let actual_crc = u16::from_le_bytes([data[data.len() - 2], data[data.len() - 1]]);
        assert_eq!(actual_crc, expected_crc);
    }

    #[test]
    fn test_contains_handshake_ack() {
        let mut data = vec![0x00, 0x00];
        data.extend_from_slice(&SebootAck::HANDSHAKE_ACK);
        data.extend_from_slice(&[0x00, 0x00]);
        assert!(contains_handshake_ack(&data));
    }

    #[test]
    fn test_contains_handshake_ack_at_start() {
        assert!(contains_handshake_ack(&SebootAck::HANDSHAKE_ACK));
    }

    #[test]
    fn test_contains_handshake_ack_not_found() {
        let data = vec![0x00; 20];
        assert!(!contains_handshake_ack(&data));
    }

    #[test]
    fn test_contains_handshake_ack_too_short() {
        let data = vec![0xEF, 0xBE, 0xAD];
        assert!(!contains_handshake_ack(&data));
    }

    #[test]
    fn test_seboot_ack_parse_success() {
        let ack = SebootAck::parse(&SebootAck::HANDSHAKE_ACK);
        assert!(ack.is_some());
        let ack = ack.unwrap();
        assert!(ack.is_success());
        assert!(ack.is_handshake_ack());
        assert_eq!(ack.frame_type, CommandType::Ack as u8);
    }

    #[test]
    fn test_seboot_ack_parse_failure() {
        let data = ack_frame(0xA5, 0x01);
        let ack = SebootAck::parse(&data).unwrap();
        assert!(!ack.is_success());
        assert!(!ack.is_handshake_ack());
        assert_eq!(ack.result, 0xA5);
        assert_eq!(ack.error_code, 0x01);
    }

    #[test]
    fn test_seboot_ack_parse_too_short() {
        let data = vec![0x00; 4];
        assert!(SebootAck::parse(&data).is_none());
    }

    #[test]
    fn test_seboot_ack_parse_no_magic() {
        let data = vec![0x00; 20];
        assert!(SebootAck::parse(&data).is_none());
    }

    #[test]
    fn test_seboot_ack_parse_with_prefix() {
        // Magic buried in noise
        let mut data = vec![0xFF; 5];
        data.extend_from_slice(&SebootAck::HANDSHAKE_ACK);
        let ack = SebootAck::parse(&data);
        assert!(ack.is_some());
        assert!(
            ack.unwrap()
                .is_success()
        );
    }

    #[test]
    fn test_seboot_ack_accepts_success_with_nonzero_status() {
        let data = ack_frame(ACK_SUCCESS, 0xA5);
        let ack = SebootAck::decode(&data).unwrap();
        assert!(ack.is_success());
        assert_eq!(ack.error_code, 0xA5);
    }

    #[test]
    fn test_seboot_ack_rejects_bad_declared_length_type_complement_and_crc() {
        let valid = SebootAck::HANDSHAKE_ACK;

        assert!(matches!(
            SebootAck::decode(&valid[..valid.len() - 1]),
            Err(AckDecodeError::InvalidLength { actual: 11 })
        ));

        let mut bad_magic = valid;
        bad_magic[0] = 0x00;
        assert!(matches!(
            SebootAck::decode(&bad_magic),
            Err(AckDecodeError::InvalidMagic { .. })
        ));

        let mut bad_length = valid;
        bad_length[4] = 11;
        assert!(matches!(
            SebootAck::decode(&bad_length),
            Err(AckDecodeError::InvalidDeclaredLength { actual: 11 })
        ));

        let mut bad_type = valid;
        bad_type[6] = 0xD2;
        assert!(matches!(
            SebootAck::decode(&bad_type),
            Err(AckDecodeError::InvalidFrameType { actual: 0xD2 })
        ));

        let mut bad_complement = valid;
        bad_complement[7] = 0x00;
        assert!(matches!(
            SebootAck::decode(&bad_complement),
            Err(AckDecodeError::InvalidComplement { .. })
        ));

        let mut bad_crc = valid;
        bad_crc[11] ^= 0xFF;
        assert!(matches!(
            SebootAck::decode(&bad_crc),
            Err(AckDecodeError::CrcMismatch { .. })
        ));
        assert!(SebootAck::parse(&bad_crc).is_none());
        assert!(!contains_handshake_ack(&bad_crc));
    }

    #[test]
    fn test_ack_scanner_skips_corrupt_frame_and_reports_offsets() {
        let mut corrupt = SebootAck::HANDSHAKE_ACK;
        corrupt[10] ^= 0xFF;
        let valid_failure = ack_frame(0xA5, 0x02);
        let mut stream = vec![0x55, 0xAA];
        stream.extend_from_slice(&corrupt);
        stream.push(0xCC);
        let expected_start = stream.len();
        stream.extend_from_slice(&valid_failure);
        stream.push(0x43);

        let matched = find_ack(&stream).unwrap();
        assert_eq!(matched.start, expected_start);
        assert_eq!(matched.end, expected_start + SebootAck::FRAME_LEN);
        assert_eq!(
            matched
                .ack
                .result,
            0xA5
        );
        assert_eq!(stream[matched.end], 0x43);
    }

    #[test]
    fn test_contains_handshake_ack_scans_past_valid_failure() {
        let mut stream = ack_frame(0xA5, 0x01).to_vec();
        stream.extend_from_slice(&ack_frame(ACK_SUCCESS, 0xA5));
        assert!(contains_handshake_ack(&stream));
        let matched = find_handshake_ack(&stream).unwrap();
        assert_eq!(matched.start, SebootAck::FRAME_LEN);
        assert_eq!(matched.end, SebootAck::FRAME_LEN * 2);
    }

    #[test]
    fn test_image_type_try_from_u32_is_exhaustive_and_fail_closed() {
        let expected = [
            ImageType::Loader,
            ImageType::Normal,
            ImageType::KvNv,
            ImageType::Efuse,
            ImageType::Otp,
            ImageType::FlashBoot,
            ImageType::Factory,
            ImageType::Version,
            ImageType::SecurityA,
            ImageType::SecurityB,
            ImageType::SecurityC,
            ImageType::ProtocolA,
            ImageType::AppsA,
            ImageType::RadioConfig,
            ImageType::Rom,
            ImageType::Emmc,
            ImageType::Database,
            ImageType::FlashBoot3892,
        ];

        for (raw, expected) in (0_u32..=17).zip(expected) {
            assert_eq!(ImageType::try_from(raw).unwrap(), expected);
        }
        assert!(matches!(
            ImageType::try_from(18),
            Err(Error::Unsupported(message)) if message.contains("18")
        ));
        assert!(matches!(
            ImageType::try_from(999),
            Err(Error::Unsupported(message)) if message.contains("999")
        ));
    }
}
