//! Data-driven target profiles.
//!
//! A profile describes the protocol and serial-entry differences of one
//! concrete chip name.  Keeping these values in one registry prevents the CLI,
//! the target factory, and firmware-name inference from drifting apart.

use {
    super::chip::ChipFamily,
    crate::{Error, Result},
};

#[cfg(feature = "native")]
use {
    super::chip::Flasher,
    crate::{
        CancelContext,
        port::{Port, SerialConfig},
    },
};

/// Protocol backend required by a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolFamily {
    /// WS63-style SEBOOT commands transported over YMODEM.
    Ws63Seboot,
    /// TypeSix/Brandy protocol.  The backend is not implemented yet.
    TypeSix,
    /// Unknown or deliberately unsupported protocol.
    Unsupported,
}

/// Whether a transport backend can currently be selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    /// A usable backend is implemented.
    Available,
    /// No usable backend exists in hisiflash.
    Unavailable,
}

impl Availability {
    /// Whether the capability can currently be selected.
    #[must_use]
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }
}

/// Highest validation level reached by a profile.
///
/// Availability and validation are deliberately separate: a shared backend can
/// be usable while a concrete product profile has only been configured from
/// reference data and still awaits protocol-vector or hardware-in-the-loop
/// validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ValidationStatus {
    /// Profile data is present, but no protocol or hardware result is claimed.
    Configured,
    /// Host-side protocol behavior is covered by automated tests.
    ProtocolTested,
    /// The exact product profile has passed hardware-in-the-loop validation.
    HardwareValidated,
}

/// AT reset command used before the boot-ROM handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtResetProfile {
    /// Command without an implicit line ending.
    pub command: &'static str,
    /// Baud rate at which the running firmware accepts the command.
    pub baud_rate: u32,
}

/// Concrete chip profile used by the serial target factory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipProfile {
    /// Canonical CLI name.
    pub name: &'static str,
    /// Backwards-compatible or marketing aliases.
    pub aliases: &'static [&'static str],
    /// Legacy broad family retained for the public API.
    pub family: ChipFamily,
    /// Protocol backend selected for this target.
    pub protocol: ProtocolFamily,
    /// Whether a serial backend is currently implemented.
    pub serial_availability: Availability,
    /// Validation level reached by this concrete serial profile.
    pub serial_validation: ValidationStatus,
    /// Whether a USB DFU backend is currently implemented in hisiflash.
    pub usb_dfu_availability: Availability,
    /// Whether bounded serial flash readback is enabled for this profile.
    pub readback_availability: Availability,
    /// Optional software-reset command sent before SEBOOT handshake.
    pub at_reset: Option<AtResetProfile>,
    /// Whether the target needs the vendor YMODEM finish-without-C quirk.
    pub finish_without_c: bool,
    /// Recommended data-transfer baud when the user did not provide one.
    pub recommended_baud: u32,
    /// Highest baud advertised for the serial backend.
    pub high_speed_baud: u32,
}

impl ChipProfile {
    /// Match a canonical name or alias, ignoring ASCII case.
    #[must_use]
    pub fn matches_name(self, candidate: &str) -> bool {
        self.name
            .eq_ignore_ascii_case(candidate)
            || self
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(candidate))
    }

    /// Validate that this profile has a selectable serial backend.
    ///
    /// Callers may use this before resolving or opening a serial port to fail
    /// fast for recognized profiles whose protocol is not implemented yet.
    pub fn validate_serial_backend(self) -> Result<()> {
        if !self
            .serial_availability
            .is_available()
        {
            return Err(Error::Unsupported(format!(
                "{} serial support is unavailable (requires {:?} backend)",
                self.name, self.protocol
            )));
        }
        if self.protocol != ProtocolFamily::Ws63Seboot {
            return Err(Error::Unsupported(format!(
                "{} requires the {:?} backend, which is not implemented",
                self.name, self.protocol
            )));
        }
        Ok(())
    }

    /// Create a native serial flasher for this concrete target profile.
    #[cfg(feature = "native")]
    pub fn create_flasher(
        self,
        port_name: &str,
        target_baud: u32,
        late_baud: bool,
        verbose: u8,
    ) -> Result<Box<dyn Flasher>> {
        self.validate_serial_backend()?;
        let flasher = super::ws63::flasher::Ws63Flasher::open(port_name, target_baud)?
            .with_late_baud(late_baud)
            .with_at_reset_profile(self.at_reset)
            .with_finish_without_c(self.finish_without_c)
            .with_verbose(verbose);
        Ok(Box::new(flasher))
    }

    /// Create a serial flasher around an existing port.
    #[cfg(feature = "native")]
    pub fn create_flasher_with_port<P: Port + 'static>(
        self,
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
            CancelContext::none(),
        )
    }

    /// Create a serial flasher around an existing port with cancellation.
    #[cfg(feature = "native")]
    pub fn create_flasher_with_port_and_cancel<P: Port + 'static>(
        self,
        port: P,
        target_baud: u32,
        late_baud: bool,
        verbose: u8,
        cancel: CancelContext,
    ) -> Result<Box<dyn Flasher>> {
        self.validate_serial_backend()?;
        let flasher = super::ws63::flasher::Ws63Flasher::with_cancel(port, target_baud, cancel)
            .with_late_baud(late_baud)
            .with_at_reset_profile(self.at_reset)
            .with_finish_without_c(self.finish_without_c)
            .with_verbose(verbose);
        Ok(Box::new(flasher))
    }

    /// Create a native serial flasher from a complete serial configuration.
    #[cfg(feature = "native")]
    pub fn create_flasher_with_config(
        self,
        config: SerialConfig,
        late_baud: bool,
        verbose: u8,
    ) -> Result<Box<dyn Flasher>> {
        self.validate_serial_backend()?;
        let flasher = super::ws63::flasher::Ws63Flasher::open_with_config(config)?
            .with_late_baud(late_baud)
            .with_at_reset_profile(self.at_reset)
            .with_finish_without_c(self.finish_without_c)
            .with_verbose(verbose);
        Ok(Box::new(flasher))
    }
}

const AVAILABLE: Availability = Availability::Available;
const UNAVAILABLE: Availability = Availability::Unavailable;
const NO_ALIASES: &[&str] = &[];

/// WS63 baseline profile.
pub const WS63_PROFILE: ChipProfile = ChipProfile {
    name: "ws63",
    aliases: NO_ALIASES,
    family: ChipFamily::Ws63,
    protocol: ProtocolFamily::Ws63Seboot,
    serial_availability: AVAILABLE,
    serial_validation: ValidationStatus::ProtocolTested,
    usb_dfu_availability: UNAVAILABLE,
    readback_availability: AVAILABLE,
    at_reset: Some(AtResetProfile {
        command: "at+rst",
        baud_rate: 115_200,
    }),
    finish_without_c: true,
    recommended_baud: 921_600,
    high_speed_baud: 921_600,
};

macro_rules! ws63_profile {
    ($name:literal, $aliases:expr, $family:expr, $at:expr, $finish_without_c:expr, $baud:expr) => {
        ChipProfile {
            name: $name,
            aliases: $aliases,
            family: $family,
            protocol: ProtocolFamily::Ws63Seboot,
            serial_availability: AVAILABLE,
            serial_validation: ValidationStatus::Configured,
            usb_dfu_availability: UNAVAILABLE,
            readback_availability: UNAVAILABLE,
            at_reset: $at,
            finish_without_c: $finish_without_c,
            recommended_baud: $baud,
            high_speed_baud: if $baud == 460_800 { 2_000_000 } else { 921_600 },
        }
    };
}

const AT_RST_115200: Option<AtResetProfile> = Some(AtResetProfile {
    command: "at+rst",
    baud_rate: 115_200,
});
const AT_RESET_9600: Option<AtResetProfile> = Some(AtResetProfile {
    command: "at+reset",
    baud_rate: 9_600,
});
const AT_CARET_RST_750000: Option<AtResetProfile> = Some(AtResetProfile {
    command: "AT^RST",
    baud_rate: 750_000,
});
const AT_NRB_115200: Option<AtResetProfile> = Some(AtResetProfile {
    command: "AT+NRB",
    baud_rate: 115_200,
});
const AT_REBOOT_115200: Option<AtResetProfile> = Some(AtResetProfile {
    command: "AT+REBOOT",
    baud_rate: 115_200,
});

/// WS53 profile using the WS63 SEBOOT serial backend.
pub const WS53_PROFILE: ChipProfile = ws63_profile!(
    "ws53",
    NO_ALIASES,
    ChipFamily::Ws53,
    AT_RST_115200,
    true,
    921_600
);
/// HI2113 profile.
pub const HI2113_PROFILE: ChipProfile =
    ws63_profile!("hi2113", NO_ALIASES, ChipFamily::Ws63, None, true, 921_600);
/// HI2131 profile.
pub const HI2131_PROFILE: ChipProfile = ws63_profile!(
    "hi2131",
    NO_ALIASES,
    ChipFamily::Ws63,
    AT_RESET_9600,
    true,
    921_600
);
/// HI2131C profile.
pub const HI2131C_PROFILE: ChipProfile = ws63_profile!(
    "hi2131c",
    NO_ALIASES,
    ChipFamily::Ws63,
    AT_RESET_9600,
    true,
    921_600
);
/// HI3322/LUOFU profile. The legacy `3322` spelling is retained as an alias.
pub const HI3322_PROFILE: ChipProfile = ws63_profile!(
    "hi3322",
    &["3322"],
    ChipFamily::Ws63,
    AT_CARET_RST_750000,
    true,
    921_600
);
/// HI3372/LUOFU profile.
pub const HI3372_PROFILE: ChipProfile = ws63_profile!(
    "hi3372",
    NO_ALIASES,
    ChipFamily::Ws63,
    AT_RESET_9600,
    true,
    921_600
);
/// NB17 profile.
pub const NB17_PROFILE: ChipProfile = ws63_profile!(
    "nb17",
    NO_ALIASES,
    ChipFamily::Ws63,
    AT_NRB_115200,
    true,
    921_600
);
/// NB17E profile.
pub const NB17E_PROFILE: ChipProfile = ws63_profile!(
    "nb17e",
    NO_ALIASES,
    ChipFamily::Ws63,
    AT_NRB_115200,
    true,
    921_600
);
/// NB18 profile.
pub const NB18_PROFILE: ChipProfile = ws63_profile!(
    "nb18",
    NO_ALIASES,
    ChipFamily::Ws63,
    AT_NRB_115200,
    true,
    921_600
);
/// SOCMN2 profile.
pub const SOCMN2_PROFILE: ChipProfile =
    ws63_profile!("socmn2", NO_ALIASES, ChipFamily::Ws63, None, true, 921_600);
/// SW21 profile.
pub const SW21_PROFILE: ChipProfile =
    ws63_profile!("sw21", NO_ALIASES, ChipFamily::Ws63, None, true, 921_600);

/// BS20 profile.
pub const BS20_PROFILE: ChipProfile = ws63_profile!(
    "bs20",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// BS20C profile.
pub const BS20C_PROFILE: ChipProfile = ws63_profile!(
    "bs20c",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// BS20H profile.
pub const BS20H_PROFILE: ChipProfile = ws63_profile!(
    "bs20h",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// Legacy broad BS2X profile retained for CLI and library compatibility.
///
/// It intentionally has no AT command because the old `bs2x` path did not
/// choose a concrete product and therefore could not safely select one reset
/// command.
pub const BS2X_PROFILE: ChipProfile =
    ws63_profile!("bs2x", NO_ALIASES, ChipFamily::Bs2x, None, false, 460_800);

/// BS21 profile.
pub const BS21_PROFILE: ChipProfile = ws63_profile!(
    "bs21",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// BS21A profile.
pub const BS21A_PROFILE: ChipProfile = ws63_profile!(
    "bs21a",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// BS21E profile.
pub const BS21E_PROFILE: ChipProfile = ws63_profile!(
    "bs21e",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// BS22 profile.
pub const BS22_PROFILE: ChipProfile = ws63_profile!(
    "bs22",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// BS26 profile.
pub const BS26_PROFILE: ChipProfile = ws63_profile!(
    "bs26",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);
/// BS27A serial profile; its USB loader/re-enumeration path is not implemented.
pub const BS27A_PROFILE: ChipProfile = ws63_profile!(
    "bs27a",
    NO_ALIASES,
    ChipFamily::Bs2x,
    AT_REBOOT_115200,
    false,
    460_800
);

/// BS25 requires the TypeSix backend and is deliberately unavailable for now.
pub const BS25_PROFILE: ChipProfile = ChipProfile {
    name: "bs25",
    aliases: NO_ALIASES,
    family: ChipFamily::Bs25,
    protocol: ProtocolFamily::TypeSix,
    serial_availability: UNAVAILABLE,
    serial_validation: ValidationStatus::Configured,
    usb_dfu_availability: UNAVAILABLE,
    readback_availability: UNAVAILABLE,
    at_reset: None,
    finish_without_c: false,
    recommended_baud: 460_800,
    high_speed_baud: 2_000_000,
};

/// Legacy SW39 placeholder retained for configuration compatibility.
pub const SW39_PROFILE: ChipProfile = ChipProfile {
    name: "sw39",
    aliases: NO_ALIASES,
    family: ChipFamily::Sw39,
    protocol: ProtocolFamily::Unsupported,
    serial_availability: UNAVAILABLE,
    serial_validation: ValidationStatus::Configured,
    usb_dfu_availability: UNAVAILABLE,
    readback_availability: UNAVAILABLE,
    at_reset: None,
    finish_without_c: true,
    recommended_baud: 921_600,
    high_speed_baud: 921_600,
};

/// Generic/auto placeholder retained for the public API.
pub const GENERIC_PROFILE: ChipProfile = ChipProfile {
    name: "generic",
    aliases: &["auto"],
    family: ChipFamily::Generic,
    protocol: ProtocolFamily::Unsupported,
    serial_availability: UNAVAILABLE,
    serial_validation: ValidationStatus::Configured,
    usb_dfu_availability: UNAVAILABLE,
    readback_availability: UNAVAILABLE,
    at_reset: None,
    finish_without_c: true,
    recommended_baud: 921_600,
    high_speed_baud: 921_600,
};

/// All known target profiles.  Availability describes hisiflash's current
/// implementation, not the chip's theoretical hardware capabilities.
pub static CHIP_PROFILES: &[&ChipProfile] = &[
    &WS63_PROFILE,
    &WS53_PROFILE,
    &HI2113_PROFILE,
    &HI2131_PROFILE,
    &HI2131C_PROFILE,
    &HI3322_PROFILE,
    &HI3372_PROFILE,
    &NB17_PROFILE,
    &NB17E_PROFILE,
    &NB18_PROFILE,
    &SOCMN2_PROFILE,
    &SW21_PROFILE,
    &BS20_PROFILE,
    &BS20C_PROFILE,
    &BS20H_PROFILE,
    &BS2X_PROFILE,
    &BS21_PROFILE,
    &BS21A_PROFILE,
    &BS21E_PROFILE,
    &BS22_PROFILE,
    &BS26_PROFILE,
    &BS27A_PROFILE,
    &BS25_PROFILE,
    &SW39_PROFILE,
    &GENERIC_PROFILE,
];

/// Find a target profile by canonical name or alias.
#[must_use]
pub fn find_chip_profile(name: &str) -> Option<&'static ChipProfile> {
    CHIP_PROFILES
        .iter()
        .copied()
        .find(|profile| profile.matches_name(name))
}

/// Return the default concrete profile for a legacy broad family.
#[must_use]
pub const fn default_profile_for_family(family: ChipFamily) -> &'static ChipProfile {
    match family {
        ChipFamily::Ws63 => &WS63_PROFILE,
        ChipFamily::Bs2x => &BS2X_PROFILE,
        ChipFamily::Bs25 => &BS25_PROFILE,
        ChipFamily::Ws53 => &WS53_PROFILE,
        ChipFamily::Sw39 => &SW39_PROFILE,
        ChipFamily::Generic => &GENERIC_PROFILE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_names_and_aliases_are_unique() {
        let mut names = std::collections::HashSet::new();
        for profile in CHIP_PROFILES {
            assert!(
                names.insert(
                    profile
                        .name
                        .to_ascii_lowercase()
                )
            );
            for alias in profile.aliases {
                assert!(names.insert(alias.to_ascii_lowercase()));
            }
        }
    }

    #[test]
    fn legacy_bs2x_has_an_independent_profile_without_at_reset() {
        let legacy = find_chip_profile("BS2X").unwrap();
        let bs21 = find_chip_profile("bs21").unwrap();

        assert_eq!(legacy.name, "bs2x");
        assert_eq!(legacy.family, ChipFamily::Bs2x);
        assert_eq!(legacy.at_reset, None);
        assert_eq!(default_profile_for_family(ChipFamily::Bs2x), legacy);
        assert_ne!(legacy, bs21);
        assert_eq!(bs21.aliases, NO_ALIASES);
        assert_eq!(bs21.at_reset, AT_REBOOT_115200);
    }

    #[test]
    fn luofu_profiles_preserve_exact_names_and_at_reset_metadata() {
        let hi3322 = find_chip_profile("Hi3322").unwrap();
        assert_eq!(hi3322.name, "hi3322");
        assert_eq!(find_chip_profile("3322"), Some(hi3322));
        assert_eq!(hi3322.protocol, ProtocolFamily::Ws63Seboot);
        assert_eq!(hi3322.serial_availability, Availability::Available);
        assert_eq!(hi3322.serial_validation, ValidationStatus::Configured);
        assert_eq!(
            hi3322.at_reset,
            Some(AtResetProfile {
                command: "AT^RST",
                baud_rate: 750_000,
            })
        );

        let hi3372 = find_chip_profile("HI3372").unwrap();
        assert_eq!(hi3372.name, "hi3372");
        assert_eq!(hi3372.protocol, ProtocolFamily::Ws63Seboot);
        assert_eq!(hi3372.serial_availability, Availability::Available);
        assert_eq!(hi3372.serial_validation, ValidationStatus::Configured);
        assert_eq!(hi3372.at_reset, AT_RESET_9600);
    }

    #[test]
    fn bs25_is_not_routed_to_ws63() {
        let profile = find_chip_profile("bs25").unwrap();
        assert_eq!(profile.protocol, ProtocolFamily::TypeSix);
        assert_eq!(profile.serial_availability, Availability::Unavailable);
        assert_eq!(profile.serial_validation, ValidationStatus::Configured);
        assert!(matches!(
            profile.validate_serial_backend(),
            Err(Error::Unsupported(message)) if message.contains("TypeSix")
        ));
        assert!(
            WS63_PROFILE
                .validate_serial_backend()
                .is_ok()
        );
    }

    #[test]
    fn usb_capability_tracks_implemented_backend() {
        assert!(
            CHIP_PROFILES
                .iter()
                .all(|profile| profile.usb_dfu_availability == Availability::Unavailable)
        );
    }

    #[test]
    fn validation_does_not_overstate_new_profiles() {
        assert_eq!(
            WS63_PROFILE.serial_validation,
            ValidationStatus::ProtocolTested
        );
        assert_eq!(BS2X_PROFILE.serial_validation, ValidationStatus::Configured);
        for profile in CHIP_PROFILES {
            assert_ne!(
                profile.serial_validation,
                ValidationStatus::HardwareValidated,
                "{} has no checked-in HIL evidence",
                profile.name
            );
        }
    }

    #[test]
    fn family_defaults_preserve_legacy_targets() {
        assert_eq!(default_profile_for_family(ChipFamily::Ws63).name, "ws63");
        assert_eq!(default_profile_for_family(ChipFamily::Bs2x).name, "bs2x");
        assert_eq!(default_profile_for_family(ChipFamily::Bs25).name, "bs25");
        assert_eq!(default_profile_for_family(ChipFamily::Ws53).name, "ws53");
    }
}
