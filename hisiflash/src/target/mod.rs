//! Target-specific implementations.

mod chip;
mod options;
mod profile;
pub mod ws63;

pub use chip::{ChipConfig, ChipFamily, ChipOps, Flasher};
pub use options::{FlashOptions, ResetPolicy, SUPPORTED_PACKET_SIZES};
pub use profile::{
    AtResetProfile, Availability, CHIP_PROFILES, ChipProfile, ProtocolFamily, ValidationStatus,
    default_profile_for_family, find_chip_profile,
};
pub use ws63::image_plan::EraseMode;
