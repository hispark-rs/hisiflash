//! Runtime options shared by target flashers.

use {
    super::ws63::image_plan::EraseMode,
    crate::{Error, Result},
    std::time::Duration,
};

/// Packet sizes supported by the vendor WS63 YMODEM extension.
pub const SUPPORTED_PACKET_SIZES: &[usize] = &[1024, 2048, 4096, 8192];

/// Policy controlling an optional device reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResetPolicy {
    /// Use the chip profile or command default.
    #[default]
    Auto,
    /// Always perform the reset; fail if the target has no safe mechanism.
    Always,
    /// Do not perform the reset.
    Never,
}

/// Runtime options for a serial flash/read session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlashOptions {
    /// Erase policy used when planning FWPKG partitions.
    pub erase_mode: EraseMode,
    /// YMODEM data packet size for non-LoaderBoot partitions.
    pub packet_size: usize,
    /// Interval between Boot ROM handshake attempts.
    pub control_interval: Duration,
    /// Software-reset policy before the Boot ROM handshake.
    pub before_reset: ResetPolicy,
    /// Verify the FWPKG header/table CRC before any LoaderBoot transfer.
    pub verify_fwpkg_crc: bool,
    /// Permit irreversible OTP/eFuse partition writes.
    pub allow_irreversible: bool,
}

impl Default for FlashOptions {
    fn default() -> Self {
        Self {
            erase_mode: EraseMode::Normal,
            packet_size: 1024,
            control_interval: Duration::from_millis(10),
            before_reset: ResetPolicy::Auto,
            verify_fwpkg_crc: true,
            allow_irreversible: false,
        }
    }
}

impl FlashOptions {
    /// Validate values before opening or using a transport.
    pub fn validate(self) -> Result<Self> {
        if !SUPPORTED_PACKET_SIZES.contains(&self.packet_size) {
            return Err(Error::Config(format!(
                "packet size {} is unsupported; expected one of 1024, 2048, 4096, 8192",
                self.packet_size
            )));
        }

        let interval_ms = self
            .control_interval
            .as_millis();
        if !(1..=30).contains(&interval_ms) {
            return Err(Error::Config(format!(
                "control interval must be between 1 and 30 milliseconds, got {interval_ms}"
            )));
        }

        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_reference_serial_flow() {
        let options = FlashOptions::default();
        assert_eq!(options.erase_mode, EraseMode::Normal);
        assert_eq!(options.packet_size, 1024);
        assert_eq!(options.control_interval, Duration::from_millis(10));
        assert_eq!(options.before_reset, ResetPolicy::Auto);
        assert!(options.verify_fwpkg_crc);
        assert!(!options.allow_irreversible);
        options
            .validate()
            .unwrap();
    }

    #[test]
    fn rejects_invalid_packet_size_and_interval() {
        assert!(
            FlashOptions {
                packet_size: 1000,
                ..FlashOptions::default()
            }
            .validate()
            .is_err()
        );
        for millis in [0, 31] {
            assert!(
                FlashOptions {
                    control_interval: Duration::from_millis(millis),
                    ..FlashOptions::default()
                }
                .validate()
                .is_err()
            );
        }
    }
}
