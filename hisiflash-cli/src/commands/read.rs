//! Bounded WS63 flash readback command.

use {
    crate::{Cli, CliError, config::Config, get_port, use_fancy_output, was_interrupted},
    anyhow::{Context, Result},
    console::style,
    hisiflash::{Availability, ChipProfile, FlashOptions, Fwpkg, ResetPolicy},
    indicatif::{ProgressBar, ProgressStyle},
    std::{
        io::{Seek, SeekFrom, Write},
        path::{Path, PathBuf},
    },
    tempfile::NamedTempFile,
};

#[derive(Debug)]
enum LoaderBootSource<'a, T> {
    Embedded(&'a T),
    External(&'a Path),
}

fn select_loaderboot_source<'a, T>(
    embedded: Option<&'a T>,
    external: Option<&'a Path>,
) -> Result<LoaderBootSource<'a, T>> {
    match (embedded, external) {
        (Some(_), Some(_)) => Err(CliError::Usage(
            "--loaderboot is only accepted when the FWPKG has no LoaderBoot partition".into(),
        )
        .into()),
        (Some(loader), None) => Ok(LoaderBootSource::Embedded(loader)),
        (None, Some(path)) => Ok(LoaderBootSource::External(path)),
        (None, None) => Err(CliError::Usage(
            "app-only FWPKG has no LoaderBoot partition; pass --loaderboot <loaderboot.bin>".into(),
        )
        .into()),
    }
}

fn ensure_not_interrupted() -> Result<()> {
    if was_interrupted() {
        Err(CliError::Cancelled("operation interrupted".into()).into())
    } else {
        Ok(())
    }
}

/// Read exactly one bounded flash range and publish only a complete,
/// no-clobber output.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cmd_read(
    cli: &Cli,
    config: &mut Config,
    firmware: &Path,
    loaderboot: Option<&PathBuf>,
    address: u32,
    size: u32,
    output: &Path,
    late_baud: bool,
    chip: &ChipProfile,
    flash_options: FlashOptions,
    reset_after: bool,
) -> Result<()> {
    chip.validate_serial_backend()?;
    if chip.readback_availability != Availability::Available {
        return Err(hisiflash::Error::Unsupported(format!(
            "serial flash readback is not enabled for {}",
            chip.name
        ))
        .into());
    }
    let flash_options = flash_options.validate()?;
    if flash_options.before_reset == ResetPolicy::Always
        && chip
            .at_reset
            .is_none()
    {
        return Err(hisiflash::Error::Unsupported(format!(
            "{} has no configured AT reset command",
            chip.name
        ))
        .into());
    }
    if size == 0 {
        return Err(CliError::Usage("--size must be greater than zero".into()).into());
    }
    address
        .checked_add(size - 1)
        .ok_or_else(|| CliError::Usage("read range exceeds 32-bit address space".into()))?;
    if output.exists() {
        return Err(CliError::Usage(format!(
            "refusing to overwrite existing output: {}",
            output.display()
        ))
        .into());
    }

    let fwpkg = Fwpkg::from_file(firmware)
        .with_context(|| format!("failed to load firmware context {}", firmware.display()))?;
    fwpkg
        .verify_crc()
        .context("firmware CRC verification failed")?;
    let loader_data =
        match select_loaderboot_source(fwpkg.loaderboot(), loaderboot.map(PathBuf::as_path))? {
            LoaderBootSource::Embedded(loader) => fwpkg
                .bin_data(loader)?
                .to_vec(),
            LoaderBootSource::External(path) => std::fs::read(path)
                .with_context(|| format!("failed to read LoaderBoot {}", path.display()))?,
        };

    let output_parent = output
        .parent()
        .filter(|parent| {
            !parent
                .as_os_str()
                .is_empty()
        })
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = NamedTempFile::new_in(output_parent).with_context(|| {
        format!(
            "failed to create temporary output in {}",
            output_parent.display()
        )
    })?;

    let port = get_port(cli, config)?;
    let effective_baud = crate::resolve_effective_baud(cli.baud, chip);
    if !cli.quiet {
        eprintln!(
            "{} Reading 0x{address:08X}..+0x{size:X} from {} at {} baud",
            style("🔎").cyan(),
            port,
            effective_baud
        );
    }

    let mut flasher = (*chip).create_flasher(&port, effective_baud, late_baud, cli.verbose)?;
    flasher.configure(flash_options)?;
    if let Err(error) = ensure_not_interrupted() {
        flasher.close();
        return Err(error);
    }
    if let Err(error) = flasher.connect() {
        flasher.close();
        return Err(error.into());
    }

    let progress = if cli.quiet || !use_fancy_output() {
        ProgressBar::hidden()
    } else {
        let progress = ProgressBar::new(u64::from(size));
        #[allow(clippy::unwrap_used)]
        progress.set_style(
            ProgressStyle::default_bar()
                .template("{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {bytes}/{total_bytes}")
                .unwrap()
                .progress_chars("#>-"),
        );
        progress.set_draw_target(indicatif::ProgressDrawTarget::stderr());
        progress
    };

    let read_result = flasher.read_flash(
        &loader_data,
        address,
        size,
        temporary.as_file_mut(),
        &mut |_name, current, _total| progress.set_position(current as u64),
    );
    if let Err(error) = read_result {
        flasher.close();
        return Err(error.into());
    }
    if let Err(error) = ensure_not_interrupted() {
        flasher.close();
        return Err(error);
    }
    if reset_after {
        if let Err(error) = flasher.reset() {
            flasher.close();
            return Err(error.into());
        }
    }
    flasher.close();

    temporary
        .as_file_mut()
        .flush()?;
    temporary
        .as_file_mut()
        .sync_all()?;
    temporary
        .as_file_mut()
        .seek(SeekFrom::Start(0))?;
    // Publishing is the commit point. Observe a cancellation requested while
    // flushing/syncing before making the complete file visible at `output`.
    ensure_not_interrupted()?;
    temporary
        .persist_noclobber(output)
        .map_err(|error| {
            anyhow::anyhow!(
                "failed to publish readback to {}: {}",
                output.display(),
                error.error
            )
        })?;

    progress.finish_and_clear();
    if !cli.quiet {
        eprintln!(
            "{} Read {} bytes to {}",
            style("✓").green(),
            size,
            output.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use {super::*, clap::Parser, hisiflash::find_chip_profile};

    #[test]
    fn loaderboot_source_is_fail_closed() {
        let embedded = ();
        let external = Path::new("external-loaderboot.bin");

        assert!(matches!(
            select_loaderboot_source(Some(&embedded), None).unwrap(),
            LoaderBootSource::Embedded(())
        ));
        assert!(matches!(
            select_loaderboot_source(None::<&()>, Some(external)).unwrap(),
            LoaderBootSource::External(path) if path == external
        ));

        let redundant = select_loaderboot_source(Some(&embedded), Some(external)).unwrap_err();
        assert!(matches!(
            redundant.downcast_ref::<CliError>(),
            Some(CliError::Usage(message))
                if message.contains("only accepted when the FWPKG has no LoaderBoot")
        ));

        let missing = select_loaderboot_source(None::<&()>, None).unwrap_err();
        assert!(matches!(
            missing.downcast_ref::<CliError>(),
            Some(CliError::Usage(message)) if message.contains("app-only FWPKG")
        ));
    }

    #[test]
    fn required_at_reset_is_rejected_before_firmware_or_port_access() {
        let cli = Cli::try_parse_from(["hisiflash", "--chip", "ws63", "list-ports"]).unwrap();
        let mut config = Config::default();
        let no_at_profile = ChipProfile {
            at_reset: None,
            ..*find_chip_profile("ws63").unwrap()
        };
        let options = FlashOptions {
            before_reset: ResetPolicy::Always,
            ..FlashOptions::default()
        };

        let error = cmd_read(
            &cli,
            &mut config,
            Path::new("firmware-does-not-need-to-exist.fwpkg"),
            None,
            0,
            1,
            Path::new("output-is-never-created.bin"),
            false,
            &no_at_profile,
            options,
            false,
        )
        .unwrap_err();

        assert!(matches!(
            error.downcast_ref::<hisiflash::Error>(),
            Some(hisiflash::Error::Unsupported(message))
                if message.contains("no configured AT reset command")
        ));
    }
}
