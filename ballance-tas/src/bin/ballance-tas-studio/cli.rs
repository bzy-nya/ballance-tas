use crate::{Options, reference};
use ballance_core::runtime::GameplayRuntime;
use ballance_tas::environment::parse_level_number;
use std::path::Path;

pub(crate) const USAGE: &str = "ballance-tas-studio [--assets DIR] [--tas FILE] [--ref FILE] [--ref-offset OFFSET] [--level 1..13|Level_XX] [--ballance-runtime] [--play] [--screenshot FILE.png] [--screenshot-frame FRAME] [--exit-after-screenshot] [--profile OUTPUT.jsonl]";

pub(crate) fn options() -> Result<Option<Options>, String> {
    let exe = std::env::current_exe().ok();
    parse(std::env::args().skip(1), exe.as_deref())
}

fn parse(
    mut args: impl Iterator<Item = String>,
    exe: Option<&Path>,
) -> Result<Option<Options>, String> {
    let mut options = Options::default();
    // Portable builds ship the runtime packs next to the executable.
    // Keep the source-tree default for cargo run and let --assets override both.
    if let Some(dir) = exe.and_then(Path::parent) {
        let assets = dir.join("assets");
        if assets.join("runtime/shared.pack").is_file()
            && assets.join("runtime/resource.pack").is_file()
        {
            options.desktop.assets = assets;
        }
    }
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--assets" => options.desktop.assets = value()?.into(),
            "--tas" => options.tas = Some(value()?.into()),
            "--ref" => options.reference = Some(value()?.into()),
            "--ref-offset" => {
                let raw = value()?;
                let secs = reference::parse_offset_secs(&raw).ok_or_else(|| {
                    "--ref-offset needs a number in seconds (e.g. 1.25, -0.5s, or 250ms)"
                })?;
                options.reference_offset_ms = secs * 1000.0;
            }
            "--level" => options.level = Some(parse_level_number(&value()?)?),
            "--ballance-runtime" => options.gameplay_runtime = GameplayRuntime::Rules,
            "--play" => options.autoplay = true,
            "--profile" => options.desktop.profile = Some(value()?.into()),
            "--screenshot" => options.desktop.screenshot = Some(value()?.into()),
            "--screenshot-frame" => {
                options.screenshot_frame = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--screenshot-frame needs a nonnegative integer")?,
                )
            }
            "--exit-after-screenshot" => options.desktop.exit_after_screenshot = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            _ => return Err(format!("Unknown argument: {arg}")),
        }
    }
    if options.desktop.exit_after_screenshot && options.desktop.screenshot.is_none() {
        return Err("--exit-after-screenshot requires --screenshot FILE.png".into());
    }
    if options.screenshot_frame.is_some()
        && (options.desktop.screenshot.is_none() || options.tas.is_none())
    {
        return Err("--screenshot-frame requires --screenshot FILE.png and --tas FILE".into());
    }
    Ok(Some(options))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_assets_follow_the_executable_unless_overridden() {
        let package = tempfile::tempdir().unwrap();
        let exe = package.path().join("TAS Studio/ballance-tas-studio");
        let assets = exe.parent().unwrap().join("assets");
        let runtime = assets.join("runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let resolve = |args: &[&str]| {
            parse(args.iter().map(|s| s.to_string()), Some(&exe))
                .unwrap()
                .unwrap()
                .desktop
                .assets
        };
        assert_eq!(resolve(&[]), Options::default().desktop.assets);
        std::fs::write(runtime.join("shared.pack"), []).unwrap();
        std::fs::write(runtime.join("resource.pack"), []).unwrap();
        assert_eq!(resolve(&[]), assets);
        assert_eq!(resolve(&["--assets", "custom"]), Path::new("custom"));
    }

    #[test]
    fn ref_offset_parses_seconds_and_milliseconds() {
        let parse_args = |args: &[&str]| parse(args.iter().map(|s| s.to_string()), None);
        assert_eq!(
            parse_args(&["--ref-offset", "1.25"])
                .unwrap()
                .unwrap()
                .reference_offset_ms,
            1250.0
        );
        assert_eq!(
            parse_args(&["--ref-offset", "-0.5s"])
                .unwrap()
                .unwrap()
                .reference_offset_ms,
            -500.0
        );
        assert_eq!(
            parse_args(&["--ref-offset", "250ms"])
                .unwrap()
                .unwrap()
                .reference_offset_ms,
            250.0
        );
        assert!(parse_args(&["--ref-offset", "bad"]).is_err());
    }
}
