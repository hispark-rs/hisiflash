//! Safe mapping from FWPKG partition metadata to WS63 SEBOOT commands.
//!
//! Planning is deliberately separated from device I/O. A caller can validate
//! every selected partition before loading LoaderBoot or erasing flash, and a
//! retry reuses the same immutable command plan instead of advancing erase
//! state a second time.

use crate::{
    error::{Error, Result},
    image::fwpkg::{FwpkgBinInfo, PartitionType},
    protocol::seboot::{FlashFormat, NvFlag, SebootFrame},
};

const ERASE_BLOCK_SIZE: u32 = 0x1000;
const RESERVED_ERASE_FLAG_FLOOR: u32 = 0xF0FF_FFFF;

/// Erase policy applied while constructing per-partition commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EraseMode {
    /// Erase each partition's declared `burn_size`, rounded up to 4 KiB.
    #[default]
    Normal,
    /// Erase the whole flash once, then program subsequent partitions without erasing.
    EraseAll,
    /// Program partitions without erasing.
    NoErase,
    /// Erase per partition and mark dedicated NV writes as maintenance updates.
    Maintenance,
}

/// Stateful part of erase planning.
///
/// Create one state per complete package plan. Do not recreate it for command
/// retries; retries must reuse the already-built [`ImageCommandPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EraseState {
    whole_flash_erase_issued: bool,
}

impl EraseState {
    /// Create fresh erase-planning state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an `EraseAll` plan has already assigned the whole-flash marker.
    pub fn whole_flash_erase_issued(&self) -> bool {
        self.whole_flash_erase_issued
    }

    fn next_erase_size(&mut self, mode: EraseMode, burn_size: u32) -> Result<u32> {
        match mode {
            EraseMode::Normal | EraseMode::Maintenance => align_erase_size(burn_size),
            EraseMode::EraseAll if !self.whole_flash_erase_issued => {
                self.whole_flash_erase_issued = true;
                Ok(u32::MAX)
            },
            EraseMode::EraseAll | EraseMode::NoErase => Ok(0),
        }
    }
}

/// Immutable SEBOOT action for one FWPKG partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageCommandPlan {
    /// Metadata-only database entry; WS63 BurnTool does not transfer it.
    Skip,
    /// LoaderBoot is transferred directly with YMODEM and has no command frame.
    Loader,
    /// Ordinary, ROM, or eMMC flash-image download (`0xD2`).
    Flash {
        /// Destination address.
        address: u32,
        /// Payload length.
        length: u32,
        /// Erase-size field carried by the command.
        erase_size: u32,
        /// Target storage format.
        format: FlashFormat,
    },
    /// Factory-data download (`0x78`).
    Factory {
        /// Destination address.
        address: u32,
        /// Payload length.
        length: u32,
        /// Erase-size field carried by the command.
        erase_size: u32,
    },
    /// Dedicated NV/KV download (`0x4B`).
    Nv {
        /// Destination address.
        address: u32,
        /// Payload length.
        length: u32,
        /// Erase-size field carried by the command.
        erase_size: u32,
        /// NV operation flag.
        flag: NvFlag,
    },
    /// OTP/eFuse download (`0xC3`).
    OtpEfuse {
        /// Payload length.
        length: u32,
    },
    /// Version-information download (`0x69`).
    Version {
        /// Payload length.
        length: u32,
    },
}

impl ImageCommandPlan {
    /// Build a command plan for one partition.
    ///
    /// Unknown and TypeSix-only partition types fail closed instead of being
    /// silently downgraded to an ordinary `0xD2` download.
    pub fn for_partition(
        bin: &FwpkgBinInfo,
        erase_mode: EraseMode,
        erase_state: &mut EraseState,
    ) -> Result<Self> {
        use PartitionType::{
            AppsA, Database, Efuse, Emmc, Factory, Flashboot, Flashboot3892, KvNv, Loader, Normal,
            Otp, ProtocolA, RadioConfig, Rom, SecurityA, SecurityB, SecurityC, Version,
        };

        if bin.partition_type != Database && bin.length == 0 {
            return Err(Error::InvalidFwpkg(format!(
                "partition '{}' must not be empty",
                bin.name
            )));
        }

        match bin.partition_type {
            Database => Ok(Self::Skip),
            Loader => Ok(Self::Loader),
            Efuse | Otp => Ok(Self::OtpEfuse { length: bin.length }),
            Version => Ok(Self::Version { length: bin.length }),
            Factory => {
                validate_burn_region(bin)?;
                Ok(Self::Factory {
                    address: bin.burn_addr,
                    length: bin.length,
                    erase_size: planned_erase_size(bin, erase_mode, erase_state)?,
                })
            },
            KvNv => {
                validate_burn_region(bin)?;
                match erase_mode {
                    EraseMode::Normal | EraseMode::Maintenance => Ok(Self::Nv {
                        address: bin.burn_addr,
                        length: bin.length,
                        erase_size: planned_erase_size(bin, erase_mode, erase_state)?,
                        flag: if erase_mode == EraseMode::Maintenance {
                            NvFlag::Maintenance
                        } else {
                            NvFlag::Normal
                        },
                    }),
                    // Vendor BurnTool deliberately uses the ordinary flash command
                    // for NV in these two modes.
                    EraseMode::EraseAll | EraseMode::NoErase => Ok(Self::Flash {
                        address: bin.burn_addr,
                        length: bin.length,
                        erase_size: planned_erase_size(bin, erase_mode, erase_state)?,
                        format: FlashFormat::Normal,
                    }),
                }
            },
            Rom => plan_flash(bin, erase_mode, erase_state, FlashFormat::Rom),
            Emmc => plan_flash(bin, erase_mode, erase_state, FlashFormat::Emmc),
            Normal | Flashboot | SecurityA | SecurityB | SecurityC | ProtocolA | AppsA
            | RadioConfig | Flashboot3892 => {
                plan_flash(bin, erase_mode, erase_state, FlashFormat::Normal)
            },
            PartitionType::Unknown(raw) => Err(Error::Unsupported(format!(
                "partition '{}' has unknown FWPKG type {raw}; refusing to use a generic flash command",
                bin.name
            ))),
            PartitionType::App
            | PartitionType::AppSign
            | PartitionType::Bt
            | PartitionType::BtSign
            | PartitionType::Dsp
            | PartitionType::DspSign
            | PartitionType::SsbSha
            | PartitionType::SsbSign
            | PartitionType::Dsp1
            | PartitionType::Dsp1Sign
            | PartitionType::Small
            | PartitionType::SmallSha
            | PartitionType::FlashBin
            | PartitionType::EmmcBin
            | PartitionType::Sha => Err(Error::Unsupported(format!(
                "partition '{}' uses TypeSix/raw FWPKG type {} which is not supported by the WS63 SEBOOT planner",
                bin.name,
                bin.partition_type
                    .as_u32()
            ))),
        }
    }

    /// Convert this plan into its SEBOOT command frame.
    ///
    /// LoaderBoot returns `None` because the ROM enters YMODEM directly after
    /// handshake.
    pub fn frame(self) -> Option<SebootFrame> {
        match self {
            Self::Skip | Self::Loader => None,
            Self::Flash {
                address,
                length,
                erase_size,
                format,
            } => Some(SebootFrame::download_flash_image(
                address, length, erase_size, format,
            )),
            Self::Factory {
                address,
                length,
                erase_size,
            } => Some(SebootFrame::download_factory_bin(
                address, length, erase_size,
            )),
            Self::Nv {
                address,
                length,
                erase_size,
                flag,
            } => Some(SebootFrame::download_nv(address, length, erase_size, flag)),
            Self::OtpEfuse { length } => Some(SebootFrame::download_otp_efuse(length)),
            Self::Version { length } => Some(SebootFrame::download_version(length)),
        }
    }
}

/// One package entry paired with its validated immutable command plan.
#[derive(Debug)]
pub struct PlannedPartition<'a> {
    /// Source FWPKG descriptor.
    pub bin: &'a FwpkgBinInfo,
    /// Command action to execute for this descriptor.
    pub command: ImageCommandPlan,
}

/// Validate and plan a complete, already-filtered partition sequence.
///
/// At most one LoaderBoot is accepted and it must precede all other selected
/// partitions. Database entries are omitted from the returned plan. An empty
/// selection, or one containing no transferable non-loader partition, fails
/// before the caller can perform LoaderBoot I/O. No erase-state changes escape
/// when validation fails.
pub fn plan_partitions<'a>(
    bins: impl IntoIterator<Item = &'a FwpkgBinInfo>,
    erase_mode: EraseMode,
) -> Result<Vec<PlannedPartition<'a>>> {
    let bins: Vec<_> = bins
        .into_iter()
        .collect();
    if bins.is_empty() {
        return Err(Error::InvalidFwpkg(
            "No partitions selected for flashing".into(),
        ));
    }
    let mut loader_seen = false;
    let mut non_loader_seen = false;

    for bin in &bins {
        if bin.is_loaderboot() {
            if loader_seen {
                return Err(Error::InvalidFwpkg(
                    "FWPKG contains more than one LoaderBoot partition".into(),
                ));
            }
            if non_loader_seen {
                return Err(Error::InvalidFwpkg(
                    "LoaderBoot must precede all other selected partitions".into(),
                ));
            }
            loader_seen = true;
        } else {
            non_loader_seen = true;
        }
    }

    let mut erase_state = EraseState::new();
    let mut planned = Vec::with_capacity(bins.len());
    for bin in bins {
        let command = ImageCommandPlan::for_partition(bin, erase_mode, &mut erase_state)?;
        if command != ImageCommandPlan::Skip {
            planned.push(PlannedPartition { bin, command });
        }
    }

    if !planned
        .iter()
        .any(|partition| partition.command != ImageCommandPlan::Loader)
    {
        return Err(Error::InvalidFwpkg(
            "No transferable non-LoaderBoot partitions selected for flashing".into(),
        ));
    }

    Ok(planned)
}

fn plan_flash(
    bin: &FwpkgBinInfo,
    erase_mode: EraseMode,
    erase_state: &mut EraseState,
    format: FlashFormat,
) -> Result<ImageCommandPlan> {
    validate_burn_region(bin)?;
    Ok(ImageCommandPlan::Flash {
        address: bin.burn_addr,
        length: bin.length,
        erase_size: planned_erase_size(bin, erase_mode, erase_state)?,
        format,
    })
}

fn planned_erase_size(
    bin: &FwpkgBinInfo,
    erase_mode: EraseMode,
    erase_state: &mut EraseState,
) -> Result<u32> {
    let erase_size = erase_state.next_erase_size(erase_mode, bin.burn_size)?;
    if erase_size != 0
        && erase_size != u32::MAX
        && bin
            .burn_addr
            .checked_add(erase_size - 1)
            .is_none()
    {
        return Err(Error::InvalidFwpkg(format!(
            "partition '{}' erase range 0x{:08X}+0x{erase_size:X} overflows u32",
            bin.name, bin.burn_addr
        )));
    }
    Ok(erase_size)
}

fn validate_burn_region(bin: &FwpkgBinInfo) -> Result<()> {
    // Vendor packages may explicitly set burn_size to zero. BurnTool preserves
    // zero (no per-image erase); it does not silently substitute payload length.
    if bin.burn_size != 0 && bin.burn_size < bin.length {
        return Err(Error::InvalidFwpkg(format!(
            "partition '{}' burn_size 0x{:X} is smaller than payload length 0x{:X}",
            bin.name, bin.burn_size, bin.length
        )));
    }
    let last_offset = bin
        .length
        .checked_sub(1)
        .ok_or_else(|| {
            Error::InvalidFwpkg(format!("partition '{}' must not be empty", bin.name))
        })?;
    if bin
        .burn_addr
        .checked_add(last_offset)
        .is_none()
    {
        return Err(Error::InvalidFwpkg(format!(
            "partition '{}' burn range 0x{:08X}+0x{:X} overflows u32",
            bin.name, bin.burn_addr, bin.length
        )));
    }
    Ok(())
}

fn align_erase_size(size: u32) -> Result<u32> {
    if size >= RESERVED_ERASE_FLAG_FLOOR {
        return Err(Error::InvalidFwpkg(format!(
            "package burn_size 0x{size:08X} is in the reserved erase-flag range"
        )));
    }
    if size % ERASE_BLOCK_SIZE == 0 {
        return Ok(size);
    }
    let aligned = size
        .checked_add(ERASE_BLOCK_SIZE - 1)
        .map(|aligned| aligned & !(ERASE_BLOCK_SIZE - 1))
        .ok_or_else(|| {
            Error::InvalidFwpkg(format!("burn_size 0x{size:08X} overflows alignment"))
        })?;
    if aligned >= RESERVED_ERASE_FLAG_FLOOR {
        return Err(Error::InvalidFwpkg(format!(
            "aligned burn_size 0x{aligned:08X} is in the reserved erase-flag range"
        )));
    }
    Ok(aligned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(partition_type: PartitionType, length: u32, burn_size: u32) -> FwpkgBinInfo {
        FwpkgBinInfo {
            name: format!("{partition_type:?}"),
            offset: 0,
            length,
            burn_addr: 0x0023_0000,
            burn_size,
            partition_type,
        }
    }

    fn erase_size(plan: ImageCommandPlan) -> u32 {
        match plan {
            ImageCommandPlan::Flash { erase_size, .. }
            | ImageCommandPlan::Factory { erase_size, .. }
            | ImageCommandPlan::Nv { erase_size, .. } => erase_size,
            other => panic!("plan has no erase size: {other:?}"),
        }
    }

    #[test]
    fn loader_has_no_command_frame() {
        let mut state = EraseState::new();
        let plan = ImageCommandPlan::for_partition(
            &bin(PartitionType::Loader, 0x100, 0x100),
            EraseMode::Normal,
            &mut state,
        )
        .unwrap();
        assert_eq!(plan, ImageCommandPlan::Loader);
        assert!(
            plan.frame()
                .is_none()
        );
        assert!(!state.whole_flash_erase_issued());
    }

    #[test]
    fn normal_uses_normal_flash_format_and_declared_burn_size() {
        let mut state = EraseState::new();
        let plan = ImageCommandPlan::for_partition(
            &bin(PartitionType::Normal, 0x100, 0x1800),
            EraseMode::Normal,
            &mut state,
        )
        .unwrap();
        assert_eq!(
            plan,
            ImageCommandPlan::Flash {
                address: 0x0023_0000,
                length: 0x100,
                erase_size: 0x2000,
                format: FlashFormat::Normal,
            }
        );
    }

    #[test]
    fn every_legacy_ws63_flash_type_has_an_explicit_normal_mapping() {
        for partition_type in [
            PartitionType::Normal,
            PartitionType::Flashboot,
            PartitionType::SecurityA,
            PartitionType::SecurityB,
            PartitionType::SecurityC,
            PartitionType::ProtocolA,
            PartitionType::AppsA,
            PartitionType::RadioConfig,
            PartitionType::Flashboot3892,
        ] {
            let mut state = EraseState::new();
            let plan = ImageCommandPlan::for_partition(
                &bin(partition_type, 0x100, 0x1000),
                EraseMode::Normal,
                &mut state,
            )
            .unwrap();
            assert!(matches!(
                plan,
                ImageCommandPlan::Flash {
                    format: FlashFormat::Normal,
                    ..
                }
            ));
        }
    }

    #[test]
    fn database_is_skipped_without_consuming_erase_state() {
        let mut state = EraseState::new();
        let plan = ImageCommandPlan::for_partition(
            &bin(PartitionType::Database, 0x100, 0x1000),
            EraseMode::EraseAll,
            &mut state,
        )
        .unwrap();
        assert_eq!(plan, ImageCommandPlan::Skip);
        assert!(
            plan.frame()
                .is_none()
        );
        assert!(!state.whole_flash_erase_issued());
    }

    #[test]
    fn factory_otp_efuse_and_version_use_dedicated_commands() {
        let mut state = EraseState::new();
        let factory = ImageCommandPlan::for_partition(
            &bin(PartitionType::Factory, 0x100, 0x1000),
            EraseMode::Normal,
            &mut state,
        )
        .unwrap();
        assert!(matches!(factory, ImageCommandPlan::Factory { .. }));
        assert_eq!(
            factory
                .frame()
                .unwrap()
                .build()[6],
            0x78
        );

        for partition_type in [PartitionType::Otp, PartitionType::Efuse] {
            let plan = ImageCommandPlan::for_partition(
                &bin(partition_type, 0x123, 0),
                EraseMode::EraseAll,
                &mut state,
            )
            .unwrap();
            assert_eq!(plan, ImageCommandPlan::OtpEfuse { length: 0x123 });
            assert_eq!(
                plan.frame()
                    .unwrap()
                    .build()[6],
                0xC3
            );
        }
        let version = ImageCommandPlan::for_partition(
            &bin(PartitionType::Version, 0x80, 0),
            EraseMode::EraseAll,
            &mut state,
        )
        .unwrap();
        assert_eq!(version, ImageCommandPlan::Version { length: 0x80 });
        assert_eq!(
            version
                .frame()
                .unwrap()
                .build()[6],
            0x69
        );
        assert!(!state.whole_flash_erase_issued());
    }

    #[test]
    fn planned_flash_frame_preserves_address_length_and_erase_size() {
        let mut state = EraseState::new();
        let mut descriptor = bin(PartitionType::Normal, 0x1234, 0x2345);
        descriptor.burn_addr = 0x0080_0000;
        let frame = ImageCommandPlan::for_partition(&descriptor, EraseMode::Normal, &mut state)
            .unwrap()
            .frame()
            .unwrap()
            .build();

        assert_eq!(
            u32::from_le_bytes(
                frame[8..12]
                    .try_into()
                    .unwrap()
            ),
            0x0080_0000
        );
        assert_eq!(
            u32::from_le_bytes(
                frame[12..16]
                    .try_into()
                    .unwrap()
            ),
            0x1234
        );
        assert_eq!(
            u32::from_le_bytes(
                frame[16..20]
                    .try_into()
                    .unwrap()
            ),
            0x3000
        );
    }

    #[test]
    fn rom_and_emmc_use_wire_format_two_and_three() {
        for (partition_type, format) in [
            (PartitionType::Rom, FlashFormat::Rom),
            (PartitionType::Emmc, FlashFormat::Emmc),
        ] {
            let mut state = EraseState::new();
            let plan = ImageCommandPlan::for_partition(
                &bin(partition_type, 0x100, 0x1000),
                EraseMode::Normal,
                &mut state,
            )
            .unwrap();
            assert!(
                matches!(plan, ImageCommandPlan::Flash { format: actual, .. } if actual == format)
            );
            let frame = plan
                .frame()
                .unwrap()
                .build();
            assert_eq!(frame[20], format as u8);
            assert_eq!(frame[21], !(format as u8));
        }
    }

    #[test]
    fn nv_uses_dedicated_command_for_normal_and_maintenance() {
        for (mode, expected_flag) in [
            (EraseMode::Normal, NvFlag::Normal),
            (EraseMode::Maintenance, NvFlag::Maintenance),
        ] {
            let mut state = EraseState::new();
            let plan = ImageCommandPlan::for_partition(
                &bin(PartitionType::KvNv, 0x100, 0x1800),
                mode,
                &mut state,
            )
            .unwrap();
            assert!(matches!(
                plan,
                ImageCommandPlan::Nv {
                    erase_size: 0x2000,
                    flag,
                    ..
                } if flag == expected_flag
            ));
        }
    }

    #[test]
    fn nv_uses_generic_flash_for_erase_all_and_no_erase() {
        for (mode, expected_erase) in [(EraseMode::EraseAll, u32::MAX), (EraseMode::NoErase, 0)] {
            let mut state = EraseState::new();
            let plan = ImageCommandPlan::for_partition(
                &bin(PartitionType::KvNv, 0x100, 0x1000),
                mode,
                &mut state,
            )
            .unwrap();
            assert_eq!(erase_size(plan), expected_erase);
            assert!(matches!(
                plan,
                ImageCommandPlan::Flash {
                    format: FlashFormat::Normal,
                    ..
                }
            ));
        }
    }

    #[test]
    fn erase_all_is_assigned_once_and_non_erasing_types_do_not_consume_it() {
        let mut state = EraseState::new();
        for partition_type in [PartitionType::Otp, PartitionType::Version] {
            ImageCommandPlan::for_partition(
                &bin(partition_type, 0x10, 0),
                EraseMode::EraseAll,
                &mut state,
            )
            .unwrap();
        }
        assert!(!state.whole_flash_erase_issued());

        let first = ImageCommandPlan::for_partition(
            &bin(PartitionType::Normal, 0x100, 0x1000),
            EraseMode::EraseAll,
            &mut state,
        )
        .unwrap();
        let second = ImageCommandPlan::for_partition(
            &bin(PartitionType::Factory, 0x100, 0x1000),
            EraseMode::EraseAll,
            &mut state,
        )
        .unwrap();
        assert_eq!(erase_size(first), u32::MAX);
        assert_eq!(erase_size(second), 0);
        assert!(state.whole_flash_erase_issued());
    }

    #[test]
    fn no_erase_never_assigns_an_erase_region() {
        let mut state = EraseState::new();
        for partition_type in [
            PartitionType::Normal,
            PartitionType::Factory,
            PartitionType::KvNv,
        ] {
            let plan = ImageCommandPlan::for_partition(
                &bin(partition_type, 0x100, 0x1000),
                EraseMode::NoErase,
                &mut state,
            )
            .unwrap();
            assert_eq!(erase_size(plan), 0);
        }
    }

    #[test]
    fn invalid_burn_region_and_reserved_flag_fail_closed() {
        let mut state = EraseState::new();
        let too_small = bin(PartitionType::Normal, 0x2000, 0x1000);
        assert!(matches!(
            ImageCommandPlan::for_partition(&too_small, EraseMode::Normal, &mut state),
            Err(Error::InvalidFwpkg(_))
        ));

        let reserved = bin(PartitionType::Normal, 0x100, RESERVED_ERASE_FLAG_FLOOR);
        assert!(matches!(
            ImageCommandPlan::for_partition(&reserved, EraseMode::Normal, &mut state),
            Err(Error::InvalidFwpkg(_))
        ));

        let rounds_into_reserved = bin(PartitionType::Normal, 0x100, RESERVED_ERASE_FLAG_FLOOR - 1);
        assert!(matches!(
            ImageCommandPlan::for_partition(&rounds_into_reserved, EraseMode::Normal, &mut state),
            Err(Error::InvalidFwpkg(_))
        ));

        let mut overflowing = bin(PartitionType::Normal, 2, 2);
        overflowing.burn_addr = u32::MAX;
        assert!(matches!(
            ImageCommandPlan::for_partition(&overflowing, EraseMode::Normal, &mut state),
            Err(Error::InvalidFwpkg(_))
        ));

        let mut erase_overflow = bin(PartitionType::Normal, 0x100, 0x100);
        erase_overflow.burn_addr = u32::MAX - 0x100;
        assert!(matches!(
            ImageCommandPlan::for_partition(&erase_overflow, EraseMode::Normal, &mut state),
            Err(Error::InvalidFwpkg(_))
        ));
    }

    #[test]
    fn transferable_zero_length_partitions_fail_closed() {
        for partition_type in [
            PartitionType::Loader,
            PartitionType::Normal,
            PartitionType::Otp,
            PartitionType::Version,
        ] {
            let mut state = EraseState::new();
            assert!(matches!(
                ImageCommandPlan::for_partition(
                    &bin(partition_type, 0, 0),
                    EraseMode::Normal,
                    &mut state
                ),
                Err(Error::InvalidFwpkg(_))
            ));
        }
    }

    #[test]
    fn zero_burn_size_is_preserved_as_explicit_no_erase() {
        let mut state = EraseState::new();
        let plan = ImageCommandPlan::for_partition(
            &bin(PartitionType::Normal, 0x2000, 0),
            EraseMode::Normal,
            &mut state,
        )
        .unwrap();
        assert_eq!(erase_size(plan), 0);
    }

    #[test]
    fn unknown_and_typesix_types_fail_closed() {
        let types = [
            PartitionType::Unknown(999),
            PartitionType::App,
            PartitionType::AppSign,
            PartitionType::Bt,
            PartitionType::BtSign,
            PartitionType::Dsp,
            PartitionType::DspSign,
            PartitionType::SsbSha,
            PartitionType::SsbSign,
            PartitionType::Dsp1,
            PartitionType::Dsp1Sign,
            PartitionType::Small,
            PartitionType::SmallSha,
            PartitionType::FlashBin,
            PartitionType::EmmcBin,
            PartitionType::Sha,
        ];
        for partition_type in types {
            let mut state = EraseState::new();
            let err = ImageCommandPlan::for_partition(
                &bin(partition_type, 0x100, 0x1000),
                EraseMode::Normal,
                &mut state,
            )
            .unwrap_err();
            assert!(matches!(err, Error::Unsupported(_)));
        }
    }

    #[test]
    fn complete_plan_rejects_duplicate_or_late_loader() {
        let loader = bin(PartitionType::Loader, 0x100, 0x100);
        let app = bin(PartitionType::Normal, 0x100, 0x1000);
        assert!(matches!(
            plan_partitions([&loader, &loader], EraseMode::Normal),
            Err(Error::InvalidFwpkg(_))
        ));
        assert!(matches!(
            plan_partitions([&app, &loader], EraseMode::Normal),
            Err(Error::InvalidFwpkg(_))
        ));
    }

    #[test]
    fn complete_plan_rejects_empty_or_database_only_selection() {
        let database = bin(PartitionType::Database, 0x100, 0x1000);
        let loader = bin(PartitionType::Loader, 0x100, 0x100);
        assert!(matches!(
            plan_partitions(std::iter::empty::<&FwpkgBinInfo>(), EraseMode::Normal),
            Err(Error::InvalidFwpkg(_))
        ));
        assert!(matches!(
            plan_partitions([&database], EraseMode::Normal),
            Err(Error::InvalidFwpkg(_))
        ));
        assert!(matches!(
            plan_partitions([&loader, &database], EraseMode::Normal),
            Err(Error::InvalidFwpkg(_))
        ));
    }

    #[test]
    fn complete_plan_returns_source_descriptor_and_immutable_command() {
        let loader = bin(PartitionType::Loader, 0x100, 0x100);
        let app = bin(PartitionType::Normal, 0x100, 0x1800);
        let planned = plan_partitions([&loader, &app], EraseMode::Normal).unwrap();
        assert_eq!(planned.len(), 2);
        assert!(std::ptr::eq(planned[0].bin, &raw const loader));
        assert_eq!(planned[0].command, ImageCommandPlan::Loader);
        assert_eq!(erase_size(planned[1].command), 0x2000);
    }
}
