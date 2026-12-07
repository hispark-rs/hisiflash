//! Chip/target abstraction for supporting multiple HiSilicon chips.
//!
//! This module provides a trait-based abstraction for different chip families,
//! allowing the same codebase to support WS63, BS2X, and other HiSilicon chips.

use {
    crate::{error::Result, image::fwpkg::Fwpkg},
    std::{fmt, io::Write},
};

#[cfg(feature = "native")]
use crate::port::{Port, SerialConfig};

/// Supported chip families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChipFamily {
    /// WS63 series (WiFi + BLE).
    #[default]
    Ws63,
    /// Legacy broad BS2X family (exact products use [`crate::ChipProfile`]).
    Bs2x,
    /// BS25 product family, which requires the TypeSix backend.
    Bs25,
    /// WS53 series.
    Ws53,
    /// SW39 series.
    Sw39,
    /// Generic HiSilicon (unknown specific type).
    Generic,
}

impl ChipFamily {
    /// Get default baud rate for this chip family.
    #[must_use]
    pub fn default_baud(&self) -> u32 {
        // All chips currently use 115200 as default
        115200
    }

    /// Get high-speed baud rate for this chip family.
    #[must_use]
    pub fn high_speed_baud(&self) -> u32 {
        match self {
            Self::Bs2x | Self::Bs25 => 2_000_000,
            _ => 921_600,
        }
    }

    /// Get recommended flash baud rate for this chip family.
    ///
    /// BS2X/BS25 chips use 460800 as the recommended rate because CH340/CH341
    /// USB-serial adapters (commonly used with these chips) are unreliable at
    /// 921600 baud, causing YMODEM transfer failures around the 2KB mark.
    /// WS63 and other chips use 921600 for maximum throughput.
    #[must_use]
    pub fn recommended_flash_baud(&self) -> u32 {
        match self {
            Self::Bs2x | Self::Bs25 => 460_800,
            _ => 921_600,
        }
    }

    /// Get supported baud rates for this chip family.
    #[must_use]
    pub fn supported_bauds(&self) -> &'static [u32] {
        match self {
            Self::Bs2x | Self::Bs25 => &[115_200, 230_400, 460_800, 921_600, 2_000_000],
            _ => &[115_200, 230_400, 460_800, 921_600],
        }
    }

    /// Check whether hisiflash implements USB DFU for this family.
    pub fn supports_usb_dfu(&self) -> bool {
        // Capability means an executable hisiflash backend, not a theoretical
        // hardware feature.  USB DFU is intentionally unavailable until the
        // dedicated transport is implemented.
        false
    }

    /// Check whether hisiflash implements eFuse operations for this family.
    pub fn supports_efuse(&self) -> bool {
        // This reports executable tool support, not the chip's hardware
        // capability.  No eFuse operation exists in the public flasher API.
        false
    }

    /// Check whether hisiflash enforces a signed-firmware policy for this family.
    pub fn requires_signed_firmware(&self) -> bool {
        // hisiflash currently neither signs nor verifies a target-specific
        // signing policy, so do not advertise this as an implemented feature.
        false
    }

    /// Parse a legacy broad-family name.
    ///
    /// This deliberately accepts only broad family names. Historical
    /// exact-product aliases such as `bs21` fail closed; call
    /// [`super::find_chip_profile`] for a concrete product so its AT reset
    /// command and baud settings are not lost by converting it to a family.
    pub fn from_name(name: &str) -> Option<Self> {
        match name
            .to_ascii_lowercase()
            .as_str()
        {
            "ws63" => Some(Self::Ws63),
            "bs2x" => Some(Self::Bs2x),
            "bs25" => Some(Self::Bs25),
            "ws53" => Some(Self::Ws53),
            "sw39" => Some(Self::Sw39),
            "generic" | "auto" => Some(Self::Generic),
            _ => None,
        }
    }
}

impl fmt::Display for ChipFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ws63 => write!(f, "WS63"),
            Self::Bs2x => write!(f, "BS2X"),
            Self::Bs25 => write!(f, "BS25"),
            Self::Ws53 => write!(f, "WS53"),
            Self::Sw39 => write!(f, "SW39"),
            Self::Generic => write!(f, "Generic"),
        }
    }
}

/// Chip configuration parameters.
#[derive(Debug, Clone)]
pub struct ChipConfig {
    /// Chip family.
    pub family: ChipFamily,
    /// Initial baud rate for handshake.
    pub init_baud: u32,
    /// Target baud rate for data transfer.
    pub target_baud: u32,
    /// Use late baud rate switch (after loaderboot).
    pub late_baud_switch: bool,
    /// Handshake timeout in seconds.
    pub handshake_timeout_secs: u32,
    /// Data transfer timeout in seconds.
    pub transfer_timeout_secs: u32,
}

impl ChipConfig {
    /// Create a new chip configuration for the given family.
    pub fn new(family: ChipFamily) -> Self {
        Self {
            family,
            init_baud: family.default_baud(),
            target_baud: family.high_speed_baud(),
            late_baud_switch: false,
            handshake_timeout_secs: 30,
            transfer_timeout_secs: 60,
        }
    }

    /// Set the target baud rate.
    #[must_use]
    pub fn with_baud(mut self, baud: u32) -> Self {
        self.target_baud = baud;
        self
    }

    /// Enable late baud rate switching.
    #[must_use]
    pub fn with_late_baud(mut self, late: bool) -> Self {
        self.late_baud_switch = late;
        self
    }

    /// Set handshake timeout.
    #[must_use]
    pub fn with_handshake_timeout(mut self, secs: u32) -> Self {
        self.handshake_timeout_secs = secs;
        self
    }
}

impl Default for ChipConfig {
    fn default() -> Self {
        Self::new(ChipFamily::default())
    }
}

/// Trait for flashing operations across all chip families.
///
/// This trait provides a unified interface for flashing firmware,
/// allowing the CLI to work with any chip family through a common API.
pub trait Flasher {
    /// Apply runtime transfer options before connecting to the target.
    ///
    /// The default preserves compatibility for third-party flasher
    /// implementations: reference defaults are accepted, while non-default
    /// controls fail explicitly instead of being silently ignored.
    fn configure(&mut self, options: super::FlashOptions) -> Result<()> {
        let options = options.validate()?;
        if options == super::FlashOptions::default() {
            Ok(())
        } else {
            Err(crate::Error::Unsupported(
                "this target does not implement configurable transfer options".into(),
            ))
        }
    }

    /// Connect to the device and perform handshake.
    fn connect(&mut self) -> Result<()>;

    /// Flash a complete FWPKG firmware package.
    ///
    /// # Arguments
    ///
    /// * `fwpkg` - The firmware package to flash
    /// * `filter` - Optional filter for partition names (None = flash all)
    /// * `progress` - Progress callback (partition_name, current_bytes,
    ///   total_bytes)
    ///
    /// The built-in WS63-style backend verifies the FWPKG header/table CRC by
    /// default before transferring LoaderBoot. Set
    /// [`super::FlashOptions::verify_fwpkg_crc`] to `false` only for an
    /// explicit unchecked workflow.
    fn flash_fwpkg(
        &mut self,
        fwpkg: &Fwpkg,
        filter: Option<&[&str]>,
        progress: &mut dyn FnMut(&str, usize, usize),
    ) -> Result<()>;

    /// Flash an app-only FWPKG using an externally supplied LoaderBoot image.
    ///
    /// Unlike [`Self::write_bins`], this preserves each partition's type and
    /// declared burn region for safe target-specific command dispatch.
    fn flash_fwpkg_with_loader(
        &mut self,
        loaderboot: &[u8],
        fwpkg: &Fwpkg,
        filter: Option<&[&str]>,
        progress: &mut dyn FnMut(&str, usize, usize),
    ) -> Result<()> {
        let _ = (loaderboot, fwpkg, filter, progress);
        Err(crate::Error::Unsupported(
            "external LoaderBoot FWPKG flashing is not supported by this target".into(),
        ))
    }

    /// Flash raw binary files as ordinary partitions.
    ///
    /// This is a low-level escape hatch: raw binaries have no typed FWPKG
    /// metadata or package CRC, so callers are responsible for validating
    /// addresses, image identity, and whether a destination is irreversible.
    fn write_bins(&mut self, loaderboot: &[u8], bins: &[(&[u8], u32)]) -> Result<()>;

    /// Erase entire flash.
    fn erase_all(&mut self) -> Result<()>;

    /// Read exactly `size` bytes from flash into a streaming output.
    fn read_flash(
        &mut self,
        loaderboot: &[u8],
        address: u32,
        size: u32,
        output: &mut dyn Write,
        progress: &mut dyn FnMut(&str, usize, usize),
    ) -> Result<()> {
        let _ = (loaderboot, address, size, output, progress);
        Err(crate::Error::Unsupported(
            "flash readback is not supported by this target".into(),
        ))
    }

    /// Reset the device.
    fn reset(&mut self) -> Result<()>;

    /// Get the connection baud rate.
    fn connection_baud(&self) -> u32;

    /// Get the target transfer baud rate (if different from connection).
    fn target_baud(&self) -> Option<u32>;

    /// Close the flasher and release resources.
    ///
    /// This method ensures the serial port is properly closed.
    /// It is safe to call even if the connection is not active.
    /// After calling this method, the flasher cannot be used.
    fn close(&mut self);

    /// Hand off the underlying serial port to a [`crate::monitor::MonitorSession`].
    ///
    /// Consumes the flasher and re-purposes its open serial handle for the
    /// monitor without going through close/reopen, which would otherwise
    /// drop the early bootlog the chip emits right after [`Self::reset`].
    ///
    /// `baud_rate` is the operating-mode baud rate (typically 115200) the
    /// device will speak after reboot, and it will be applied to the handle
    /// before returning.
    ///
    /// The default implementation returns [`Error::Unsupported`]. Concrete
    /// flashers backed by a real serial port should override.
    ///
    /// Only available with the `native` feature.
    #[cfg(feature = "native")]
    fn into_monitor(self: Box<Self>, _baud_rate: u32) -> Result<crate::monitor::MonitorSession> {
        Err(crate::error::Error::Unsupported(
            "Flasher does not support monitor handoff".into(),
        ))
    }
}

impl ChipFamily {
    /// Create a flasher instance for this chip family (native platforms).
    ///
    /// This is the main entry point for creating chip-specific flashers.
    ///
    /// # Arguments
    ///
    /// * `port_name` - Serial port name (e.g., "/dev/ttyUSB0")
    /// * `target_baud` - Target baud rate for data transfer
    /// * `late_baud` - Use late baud rate switch (after LoaderBoot)
    /// * `verbose` - Verbose output level
    ///
    /// # Returns
    ///
    /// A boxed flasher instance implementing the `Flasher` trait
    #[cfg(feature = "native")]
    pub fn create_flasher(
        &self,
        port_name: &str,
        target_baud: u32,
        late_baud: bool,
        verbose: u8,
    ) -> Result<Box<dyn Flasher>> {
        super::default_profile_for_family(*self).create_flasher(
            port_name,
            target_baud,
            late_baud,
            verbose,
        )
    }

    /// Create a flasher with an existing port (generic, works for any Port
    /// type).
    ///
    /// This is useful for testing or custom port implementations.
    #[cfg(feature = "native")]
    pub fn create_flasher_with_port<P: Port + 'static>(
        &self,
        port: P,
        target_baud: u32,
        late_baud: bool,
        verbose: u8,
    ) -> Result<Box<dyn Flasher>> {
        self.create_flasher_with_port_and_cancel(
            port,
            target_baud,
            late_baud,
            verbose,
            crate::CancelContext::none(),
        )
    }

    /// Create a flasher with an existing port and explicit cancel context.
    ///
    /// This is the recommended way to create a flasher when you want to
    /// support cancellation (Ctrl-C) from the embedding application.
    #[cfg(feature = "native")]
    pub fn create_flasher_with_port_and_cancel<P: Port + 'static>(
        &self,
        port: P,
        target_baud: u32,
        late_baud: bool,
        verbose: u8,
        cancel: crate::CancelContext,
    ) -> Result<Box<dyn Flasher>> {
        super::default_profile_for_family(*self).create_flasher_with_port_and_cancel(
            port,
            target_baud,
            late_baud,
            verbose,
            cancel,
        )
    }

    /// Create a flasher with full serial configuration (P0: 完整配置支持).
    ///
    /// This allows customization of all serial port parameters including
    /// baud rate, data bits, parity, stop bits, and flow control.
    ///
    /// # Arguments
    ///
    /// * `config` - Serial port configuration
    /// * `late_baud` - Use late baud rate switch (after LoaderBoot)
    /// * `verbose` - Verbose output level
    ///
    /// # Returns
    ///
    /// A boxed flasher instance implementing the `Flasher` trait
    #[cfg(feature = "native")]
    pub fn create_flasher_with_config(
        &self,
        config: SerialConfig,
        late_baud: bool,
        verbose: u8,
    ) -> Result<Box<dyn Flasher>> {
        super::default_profile_for_family(*self)
            .create_flasher_with_config(config, late_baud, verbose)
    }
}

/// Trait for chip-specific implementations.
///
/// This trait allows different chip families to have custom behavior
/// while sharing common flashing logic.
pub trait ChipOps {
    /// Get the chip family.
    fn family(&self) -> ChipFamily;

    /// Get the chip configuration.
    fn config(&self) -> &ChipConfig;

    /// Prepare a binary for flashing (e.g., add signing header).
    fn prepare_binary(&self, data: &[u8], _addr: u32) -> Result<Vec<u8>> {
        // Default: return data unchanged
        Ok(data.to_vec())
    }

    /// Check if a binary needs signing.
    fn needs_signing(&self, _addr: u32) -> bool {
        false
    }

    /// Get the flash base address for this chip.
    fn flash_base(&self) -> u32 {
        0x00000000
    }

    /// Get the maximum flash size for this chip.
    fn flash_size(&self) -> u32 {
        0x00800000 // 8MB default
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[test]
    fn test_chip_family_from_name() {
        assert_eq!(ChipFamily::from_name("ws63"), Some(ChipFamily::Ws63));
        assert_eq!(ChipFamily::from_name("BS2X"), Some(ChipFamily::Bs2x));
        assert_eq!(ChipFamily::from_name("bs21"), None);
        assert_eq!(ChipFamily::from_name("bs25"), Some(ChipFamily::Bs25));
        assert_eq!(ChipFamily::from_name("ws53"), Some(ChipFamily::Ws53));
        assert_eq!(ChipFamily::from_name("sw39"), Some(ChipFamily::Sw39));
        assert_eq!(ChipFamily::from_name("generic"), Some(ChipFamily::Generic));
        assert_eq!(ChipFamily::from_name("auto"), Some(ChipFamily::Generic));
        assert_eq!(ChipFamily::from_name("unknown"), None);
        assert_eq!(ChipFamily::from_name(""), None);
    }

    #[test]
    fn test_chip_family_from_name_case_insensitive() {
        assert_eq!(ChipFamily::from_name("WS63"), Some(ChipFamily::Ws63));
        assert_eq!(ChipFamily::from_name("Ws63"), Some(ChipFamily::Ws63));
        assert_eq!(ChipFamily::from_name("BS25"), Some(ChipFamily::Bs25));
    }

    #[test]
    fn test_chip_config_defaults() {
        let config = ChipConfig::new(ChipFamily::Ws63);
        assert_eq!(config.init_baud, 115200);
        assert_eq!(config.target_baud, 921600);
        assert!(!config.late_baud_switch);
        assert_eq!(config.handshake_timeout_secs, 30);
        assert_eq!(config.transfer_timeout_secs, 60);
    }

    #[test]
    fn test_chip_config_bs2x_defaults() {
        let config = ChipConfig::new(ChipFamily::Bs2x);
        assert_eq!(config.init_baud, 115200);
        assert_eq!(config.target_baud, 2_000_000);
    }

    #[test]
    fn test_chip_config_builder() {
        let config = ChipConfig::new(ChipFamily::Ws63)
            .with_baud(460800)
            .with_late_baud(true)
            .with_handshake_timeout(10);
        assert_eq!(config.target_baud, 460800);
        assert!(config.late_baud_switch);
        assert_eq!(config.handshake_timeout_secs, 10);
    }

    #[test]
    fn test_chip_config_default_trait() {
        let config = ChipConfig::default();
        assert_eq!(config.family, ChipFamily::Ws63); // Default is Ws63
    }

    #[test]
    fn test_chip_family_default() {
        let family = ChipFamily::default();
        assert_eq!(family, ChipFamily::Ws63);
    }

    #[test]
    fn test_family_defaults_do_not_guess_product_at_reset() {
        assert_eq!(
            super::super::default_profile_for_family(ChipFamily::Ws63)
                .at_reset
                .unwrap()
                .command,
            "at+rst"
        );
        assert_eq!(
            super::super::default_profile_for_family(ChipFamily::Bs2x).at_reset,
            None
        );
        assert_eq!(
            super::super::default_profile_for_family(ChipFamily::Bs25).at_reset,
            None
        );
    }

    #[test]
    fn test_exact_profile_is_not_implicitly_parsed_as_a_family() {
        let profile = super::super::find_chip_profile("hi2131").unwrap();
        assert_eq!(profile.name, "hi2131");
        assert_eq!(
            profile
                .at_reset
                .unwrap()
                .command,
            "at+reset"
        );
        assert_eq!(
            profile
                .at_reset
                .unwrap()
                .baud_rate,
            9_600
        );
        assert_eq!(ChipFamily::from_name("hi2131"), None);
        assert_eq!(ChipFamily::from_name("bs21"), None);
        assert_eq!(ChipFamily::from_name("hi3322"), None);
        assert_eq!(ChipFamily::from_name("3322"), None);
    }

    #[test]
    fn test_chip_family_display() {
        assert_eq!(ChipFamily::Ws63.to_string(), "WS63");
        assert_eq!(ChipFamily::Bs2x.to_string(), "BS2X");
        assert_eq!(ChipFamily::Bs25.to_string(), "BS25");
        assert_eq!(ChipFamily::Ws53.to_string(), "WS53");
        assert_eq!(ChipFamily::Sw39.to_string(), "SW39");
        assert_eq!(ChipFamily::Generic.to_string(), "Generic");
    }

    #[test]
    fn test_chip_family_default_baud() {
        // All chips use 115200 as default
        for family in [
            ChipFamily::Ws63,
            ChipFamily::Bs2x,
            ChipFamily::Bs25,
            ChipFamily::Generic,
        ] {
            assert_eq!(family.default_baud(), 115200, "Failed for {family}");
        }
    }

    #[test]
    fn test_chip_family_high_speed_baud() {
        assert_eq!(ChipFamily::Ws63.high_speed_baud(), 921_600);
        assert_eq!(ChipFamily::Bs2x.high_speed_baud(), 2_000_000);
        assert_eq!(ChipFamily::Bs25.high_speed_baud(), 2_000_000);
        assert_eq!(ChipFamily::Generic.high_speed_baud(), 921_600);
    }

    #[test]
    fn test_chip_family_supported_bauds() {
        let ws63_bauds = ChipFamily::Ws63.supported_bauds();
        assert!(ws63_bauds.contains(&115_200));
        assert!(ws63_bauds.contains(&921_600));
        assert!(!ws63_bauds.contains(&2_000_000));

        let bs2x_bauds = ChipFamily::Bs2x.supported_bauds();
        assert!(bs2x_bauds.contains(&2_000_000));
    }

    #[test]
    fn test_chip_family_usb_dfu() {
        for family in [
            ChipFamily::Ws63,
            ChipFamily::Bs2x,
            ChipFamily::Bs25,
            ChipFamily::Ws53,
            ChipFamily::Sw39,
            ChipFamily::Generic,
        ] {
            assert!(!family.supports_usb_dfu());
        }
    }

    #[test]
    fn test_chip_family_efuse() {
        for family in [
            ChipFamily::Ws63,
            ChipFamily::Bs2x,
            ChipFamily::Bs25,
            ChipFamily::Ws53,
            ChipFamily::Sw39,
            ChipFamily::Generic,
        ] {
            assert!(!family.supports_efuse());
        }
    }

    #[test]
    fn test_chip_family_signed_firmware() {
        for family in [
            ChipFamily::Ws63,
            ChipFamily::Bs2x,
            ChipFamily::Bs25,
            ChipFamily::Ws53,
            ChipFamily::Sw39,
            ChipFamily::Generic,
        ] {
            assert!(!family.requires_signed_firmware());
        }
    }

    #[test]
    fn test_chip_family_clone_eq() {
        let a = ChipFamily::Ws63;
        let b = a;
        assert_eq!(a, b);

        let c = ChipFamily::Bs2x;
        assert_ne!(a, c);
    }

    #[test]
    fn test_chip_family_hash() {
        use std::collections::HashSet;
        let mut set = HashSet::new();
        set.insert(ChipFamily::Ws63);
        set.insert(ChipFamily::Bs2x);
        set.insert(ChipFamily::Ws63); // duplicate
        assert_eq!(set.len(), 2);
    }

    #[cfg(feature = "native")]
    #[test]
    fn test_create_flasher_legacy_bs2x_uses_available_seboot_backend() {
        let result = ChipFamily::Bs2x.create_flasher("/dev/null", 115200, false, 0);
        assert!(!matches!(result, Err(Error::Unsupported(_))));
    }

    #[cfg(feature = "native")]
    #[test]
    fn test_create_flasher_unsupported_chip() {
        let result = ChipFamily::Bs25.create_flasher("/dev/null", 115200, false, 0);
        assert!(matches!(result, Err(Error::Unsupported(_))));

        let result = ChipFamily::Generic.create_flasher("/dev/null", 115200, false, 0);
        assert!(matches!(result, Err(Error::Unsupported(_))));
    }
}
