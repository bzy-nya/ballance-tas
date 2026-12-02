use ballance_core::runtime::GameplayRuntime;
use ballance_tas::gui::{Options, Renderer, run};

const USAGE: &str = "ballance-tas-gui [--assets DIR] [--tas FILE] [--ref FILE] [--level 1..13] [--ballance-runtime] [--play] [--renderer vulkan|metal] [--screenshot FILE.png] [--screenshot-frame FRAME] [--exit-after-screenshot] [--profile OUTPUT.jsonl]";

fn options() -> Result<Option<Options>, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--assets" => options.desktop.assets = value()?.into(),
            "--tas" => options.tas = Some(value()?.into()),
            "--ref" => options.reference = Some(value()?.into()),
            "--level" => {
                let level = value()?.parse().map_err(|_| "--level needs 1..13")?;
                if !(1..=13).contains(&level) {
                    return Err("--level needs 1..13".into());
                }
                options.level = Some(level);
            }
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
            "--renderer" => {
                options.desktop.renderer = match value()?.as_str() {
                    "vulkan" => Renderer::Vulkan,
                    "metal" if cfg!(target_os = "macos") => Renderer::Metal,
                    "metal" => return Err("Metal is available on macOS".into()),
                    _ => return Err("--renderer needs vulkan or metal".into()),
                }
            }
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
fn main() {
    match options() {
        Ok(Some(options)) => run(options),
        Ok(None) => (),
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            std::process::exit(2);
        }
    }
}
