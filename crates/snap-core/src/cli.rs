//! 可写进脚本的命令行：不打开界面、不经单实例转交，在当前进程里截图或识别后退出。
//!
//! 与 `--action <名称>` 的区别：`--action` 只是让正在运行的应用打开对应的交互界面，没有结果可取；
//! 这里的子命令直接产出结果（文件路径、图片字节或识别文字），便于脚本串联。
//!
//! ```text
//! snap-desk capture [-o <文件>|-] [--region X,Y,W,H] [--primary] [--cursor]
//! snap-desk ocr [<图片>|-] [--region X,Y,W,H] [--primary] [--json] [--merge-lines|--keep-lines]
//! ```
//!
//! 坐标约定：`--region` 为全局物理像素（与系统显示设置里的分辨率一致，主屏左上角为 0,0，
//! 主屏左侧、上方的屏幕为负坐标），换算到截图内坐标后交给 [`crate::capture::Rect`] 校验。
//! macOS 的截图只含鼠标所在屏（加 `--primary` 时为主屏），区域须落在该屏内。
//!
//! 本模块只做解析与执行，结果写入调用方给的输出流；控制台对接、退出码由应用入口负责。
use crate::capture::{self, Rect};
use crate::recognition::{self, ocr, Engines};
use crate::settings::{self, Settings};
use image::RgbaImage;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// 用法说明；`help` 子命令与参数错误时输出。
pub const USAGE: &str = "\
用法：
  snap-desk capture [-o <文件>|-] [--region X,Y,W,H] [--primary] [--cursor]
      截图。不带 -o 时按设置的格式与命名存入截图保存目录；-o 的扩展名决定格式
      （.png / .jpg / .webp / .pdf）；-o - 把 PNG 写到标准输出（须重定向）。
      输出保存后的文件路径。
  snap-desk ocr [<图片>|-] [--region X,Y,W,H] [--primary] [--json] [--merge-lines|--keep-lines]
      文字识别，结果写到标准输出。给出图片路径时识别该图片（- 为从标准输入读取），
      否则先截图再识别。使用设置中的 OCR 引擎；默认按设置决定是否合并换行。
      --json 输出含逐行文字与位置的完整结果。
  snap-desk help | version

选项：
  --region X,Y,W,H  只取该区域：全局物理像素坐标与宽高（识别图片时为图片内坐标）
  --primary         只截主显示器
  --cursor          截图包含鼠标指针

退出码：0 成功，1 执行失败，2 参数错误。
打开交互界面请用 snap-desk --action <capture|pin|record|history|translate|shelf|ocr>。";

/// 截图输出位置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// 按设置的格式与命名规则存入截图保存目录。
    SaveDirectory,
    /// 指定文件，格式由扩展名决定。
    File(PathBuf),
    /// PNG 字节写到标准输出。
    Stdout,
}

/// OCR 的图片来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Screen,
    File(PathBuf),
    Stdin,
}

/// 截屏参数；`region` 为全局物理像素 (x, y, 宽, 高)。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shot {
    pub region: Option<(i32, i32, u32, u32)>,
    pub primary: bool,
    pub cursor: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Capture { shot: Shot, output: Output },
    Ocr {
        source: Source,
        shot: Shot,
        json: bool,
        /// None 时沿用设置里的“自动合并换行”。
        merge_lines: Option<bool>,
    },
}

/// 命令行出错的类别，对应不同退出码。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// 参数不合法：退出码 2，并附用法。
    Usage(String),
    /// 截图、识别或写出失败：退出码 1。
    Failed(String),
}

impl Error {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => 2,
            Self::Failed(_) => 1,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Usage(message) | Self::Failed(message) => message,
        }
    }
}

/// 识别第一个参数（不含程序路径）是否为子命令。不是时返回 `Ok(None)`，按原样启动界面：
/// 托盘启动、`--action`、`--polish` 等以 `--` 开头的参数都不受影响。
/// `-h` / `--help` / `--version` 也在这里处理，避免它们启动一个托盘实例。
pub fn parse(args: &[String]) -> Result<Option<Command>, Error> {
    let Some(first) = args.first() else {
        return Ok(None);
    };
    let rest = &args[1..];
    let command = match first.as_str() {
        "help" | "-h" | "--help" => Command::Help,
        "version" | "--version" => Command::Version,
        "capture" => parse_capture(rest)?,
        "ocr" => parse_ocr(rest)?,
        _ => return Ok(None),
    };
    Ok(Some(command))
}

fn parse_capture(args: &[String]) -> Result<Command, Error> {
    let mut shot = Shot::default();
    let mut output = Output::SaveDirectory;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if shot_option(&mut shot, arg, &mut iter)? {
            continue;
        }
        match arg.as_str() {
            "-o" | "--output" => {
                let value = value_of(arg, &mut iter)?;
                output = if value == "-" {
                    Output::Stdout
                } else {
                    Output::File(PathBuf::from(value))
                };
            }
            other => return Err(unknown(other)),
        }
    }
    Ok(Command::Capture { shot, output })
}

fn parse_ocr(args: &[String]) -> Result<Command, Error> {
    let mut shot = Shot::default();
    let mut source = None;
    let mut json = false;
    let mut merge_lines = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if shot_option(&mut shot, arg, &mut iter)? {
            continue;
        }
        match arg.as_str() {
            "--json" => json = true,
            "--merge-lines" => merge_lines = Some(true),
            "--keep-lines" => merge_lines = Some(false),
            "-" => set_source(&mut source, Source::Stdin)?,
            other if !other.starts_with('-') => set_source(&mut source, Source::File(PathBuf::from(other)))?,
            other => return Err(unknown(other)),
        }
    }
    let source = source.unwrap_or(Source::Screen);
    if source != Source::Screen && (shot.primary || shot.cursor) {
        return Err(Error::Usage("识别图片文件时不能使用 --primary 或 --cursor。".into()));
    }
    Ok(Command::Ocr { source, shot, json, merge_lines })
}

fn set_source(slot: &mut Option<Source>, source: Source) -> Result<(), Error> {
    if slot.replace(source).is_some() {
        return Err(Error::Usage("只能识别一张图片。".into()));
    }
    Ok(())
}

/// 截屏相关的公共选项；是其中之一时消费参数并返回 true。
fn shot_option<'a>(
    shot: &mut Shot,
    arg: &str,
    iter: &mut impl Iterator<Item = &'a String>,
) -> Result<bool, Error> {
    match arg {
        "--primary" => shot.primary = true,
        "--cursor" => shot.cursor = true,
        "--region" => shot.region = Some(parse_region(value_of(arg, iter)?)?),
        _ => match arg.strip_prefix("--region=") {
            Some(value) => shot.region = Some(parse_region(value)?),
            None => return Ok(false),
        },
    }
    Ok(true)
}

fn value_of<'a>(name: &str, iter: &mut impl Iterator<Item = &'a String>) -> Result<&'a str, Error> {
    iter.next()
        .map(String::as_str)
        .ok_or_else(|| Error::Usage(format!("{name} 需要一个值。")))
}

fn unknown(arg: &str) -> Error {
    Error::Usage(format!("未知参数：{arg}"))
}

/// `X,Y,W,H`：坐标可为负（主屏左侧、上方的屏幕），宽高须为正。
fn parse_region(value: &str) -> Result<(i32, i32, u32, u32), Error> {
    let invalid = || Error::Usage(format!("--region 应为 X,Y,W,H（如 0,0,800,600），实际为：{value}"));
    let parts: Vec<&str> = value.split(',').map(str::trim).collect();
    let [x, y, w, h] = parts.as_slice() else {
        return Err(invalid());
    };
    let (x, y) = (x.parse().map_err(|_| invalid())?, y.parse().map_err(|_| invalid())?);
    let (w, h): (u32, u32) = (w.parse().map_err(|_| invalid())?, h.parse().map_err(|_| invalid())?);
    if w == 0 || h == 0 {
        return Err(invalid());
    }
    Ok((x, y, w, h))
}

/// 全局物理像素区域换算为截图内坐标：减去截图左上角在全局中的位置，再按截图尺寸校验。
/// 区域必须完全落在截图内，不静默裁剪，避免脚本拿到与预期尺寸不同的图片。
pub fn desktop_rect(
    region: (i32, i32, u32, u32),
    origin: (i32, i32),
    size: (u32, u32),
) -> Result<Rect, String> {
    let (x, y, width, height) = region;
    let left = i64::from(x) - i64::from(origin.0);
    let top = i64::from(y) - i64::from(origin.1);
    let outside = || {
        format!(
            "区域 {x},{y},{width},{height} 超出可截取范围（左上角 {},{}，{}×{}）。",
            origin.0, origin.1, size.0, size.1
        )
    };
    let rect = Rect {
        x: u32::try_from(left).map_err(|_| outside())?,
        y: u32::try_from(top).map_err(|_| outside())?,
        width,
        height,
    };
    rect.validate(size.0, size.1).map_err(|_| outside())
}

/// 应用提供的运行环境。
pub struct Context<'a> {
    /// 设置文件；None 时使用默认设置。
    pub settings_path: Option<&'a Path>,
    /// 应用版本（snap-core 自身版本固定为 0.0.0，不能代表产品版本）。
    pub version: &'a str,
}

/// 执行子命令。读取设置时的警告写入 `err`，不中断执行。
/// `out` 只写结果（路径、文字、JSON 或图片字节），便于脚本直接取用。
pub fn run(
    command: &Command,
    context: &Context,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Error> {
    let write_failed = |e: std::io::Error| Error::Failed(format!("写出结果失败：{e}"));
    let settings_path = context.settings_path;
    match command {
        Command::Help => writeln!(out, "{USAGE}").map_err(write_failed),
        Command::Version => writeln!(out, "snap-desk {}", context.version).map_err(write_failed),
        Command::Capture { shot, output } => {
            let settings = load_settings(settings_path, err);
            let image = screenshot(shot).map_err(Error::Failed)?;
            match output {
                Output::Stdout => {
                    let mut bytes = std::io::Cursor::new(Vec::new());
                    image
                        .write_to(&mut bytes, image::ImageFormat::Png)
                        .map_err(|e| Error::Failed(format!("图片编码失败：{e}")))?;
                    out.write_all(bytes.get_ref()).map_err(write_failed)?;
                }
                Output::File(path) => {
                    // 相对路径按当前目录解析：写出时在目标同目录建临时文件，需要明确的父目录。
                    let path = std::path::absolute(path)
                        .map_err(|e| Error::Failed(format!("无法解析输出路径：{e}")))?;
                    crate::export::write_file(&path, &image, &settings.export).map_err(Error::Failed)?;
                    writeln!(out, "{}", path.display()).map_err(write_failed)?;
                }
                Output::SaveDirectory => {
                    let directory = crate::export::save_directory(settings.export.remember_directory)
                        .ok_or_else(|| Error::Failed("无法定位截图保存目录，请用 -o 指定文件。".into()))?;
                    let path = crate::export::quick_save(&image, &settings.export, &directory)
                        .map_err(Error::Failed)?;
                    writeln!(out, "{}", path.display()).map_err(write_failed)?;
                }
            }
            out.flush().map_err(write_failed)
        }
        Command::Ocr { source, shot, json, merge_lines } => {
            let settings = load_settings(settings_path, err);
            let image = match source {
                Source::Screen => screenshot(shot),
                Source::File(path) => std::fs::read(path)
                    .map_err(|e| format!("无法读取图片 {}：{e}", path.display()))
                    .and_then(|bytes| decode(&bytes))
                    .and_then(|image| crop(image, shot.region)),
                Source::Stdin => {
                    let mut bytes = Vec::new();
                    std::io::stdin()
                        .read_to_end(&mut bytes)
                        .map_err(|e| format!("无法从标准输入读取图片：{e}"))
                        .and_then(|_| decode(&bytes))
                        .and_then(|image| crop(image, shot.region))
                }
            }
            .map_err(Error::Failed)?;
            // 进程内临时持有引擎：识别一次即退出，不需要像应用那样空闲回收。
            let engines = Engines::default();
            let mut result = recognition::recognize(&image, &settings, &engines).map_err(Error::Failed)?;
            if let Some(merge) = merge_lines {
                result.merge_lines = *merge;
            }
            if *json {
                serde_json::to_writer_pretty(&mut *out, &result)
                    .map_err(|e| Error::Failed(format!("写出结果失败：{e}")))?;
                writeln!(out).map_err(write_failed)?;
            } else {
                let text = ocr::initial_text(&result);
                if !text.is_empty() {
                    writeln!(out, "{text}").map_err(write_failed)?;
                }
            }
            out.flush().map_err(write_failed)
        }
    }
}

fn load_settings(path: Option<&Path>, err: &mut dyn Write) -> Settings {
    let Some(path) = path else {
        return Settings::default();
    };
    let (settings, warning) = settings::load(path);
    if let Some(warning) = warning {
        let _ = writeln!(err, "警告：{warning}");
    }
    settings
}

/// 截屏（不枚举窗口候选，只拍屏），有区域时按全局坐标裁剪。
fn screenshot(shot: &Shot) -> Result<RgbaImage, String> {
    let desktop = capture::capture(shot.primary, shot.cursor, false)?;
    match shot.region {
        None => Ok(desktop.image),
        Some(region) => {
            let rect = desktop_rect(region, (desktop.x, desktop.y), desktop.image.dimensions())?;
            capture::compose(&desktop.image, rect, &[])
        }
    }
}

fn decode(bytes: &[u8]) -> Result<RgbaImage, String> {
    image::load_from_memory(bytes)
        .map(|image| image.to_rgba8())
        .map_err(|e| format!("无法解码图片：{e}"))
}

/// 图片文件的区域是图片内坐标（左上角为 0,0）。
fn crop(image: RgbaImage, region: Option<(i32, i32, u32, u32)>) -> Result<RgbaImage, String> {
    match region {
        None => Ok(image),
        Some(region) => {
            let rect = desktop_rect(region, (0, 0), image.dimensions())?;
            capture::compose(&image, rect, &[])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn gui_arguments_are_not_subcommands() {
        assert_eq!(parse(&args(&[])), Ok(None));
        assert_eq!(parse(&args(&["--action", "capture"])), Ok(None));
        assert_eq!(parse(&args(&["--capture"])), Ok(None));
        assert_eq!(parse(&args(&["--autostart"])), Ok(None));
        assert_eq!(parse(&args(&["--polish", "a.mp4"])), Ok(None));
    }

    #[test]
    fn parses_capture() {
        assert_eq!(
            parse(&args(&["capture"])),
            Ok(Some(Command::Capture { shot: Shot::default(), output: Output::SaveDirectory }))
        );
        assert_eq!(
            parse(&args(&["capture", "--region=-1920,0,800,600", "-o", "a.png", "--primary", "--cursor"])),
            Ok(Some(Command::Capture {
                shot: Shot { region: Some((-1920, 0, 800, 600)), primary: true, cursor: true },
                output: Output::File("a.png".into()),
            }))
        );
        assert_eq!(
            parse(&args(&["capture", "--output", "-"])),
            Ok(Some(Command::Capture { shot: Shot::default(), output: Output::Stdout }))
        );
    }

    #[test]
    fn parses_ocr() {
        assert_eq!(
            parse(&args(&["ocr"])),
            Ok(Some(Command::Ocr { source: Source::Screen, shot: Shot::default(), json: false, merge_lines: None }))
        );
        assert_eq!(
            parse(&args(&["ocr", "shot.png", "--json", "--keep-lines", "--region", "10,20,30,40"])),
            Ok(Some(Command::Ocr {
                source: Source::File("shot.png".into()),
                shot: Shot { region: Some((10, 20, 30, 40)), ..Shot::default() },
                json: true,
                merge_lines: Some(false),
            }))
        );
        assert!(matches!(
            parse(&args(&["ocr", "-", "--merge-lines"])),
            Ok(Some(Command::Ocr { source: Source::Stdin, merge_lines: Some(true), .. }))
        ));
    }

    #[test]
    fn rejects_bad_arguments() {
        for bad in [
            &["capture", "--bogus"][..],
            &["capture", "-o"],
            &["capture", "--region", "1,2,3"],
            &["capture", "--region", "1,2,0,4"],
            &["capture", "--region", "a,b,c,d"],
            &["ocr", "a.png", "b.png"],
            &["ocr", "a.png", "--primary"],
        ] {
            let result = parse(&args(bad));
            assert!(matches!(result, Err(Error::Usage(_))), "{bad:?} -> {result:?}");
            assert_eq!(result.unwrap_err().exit_code(), 2);
        }
    }

    #[test]
    fn converts_global_region_to_desktop_rect() {
        // 主屏左侧有一块 1920 宽的副屏：截图原点为 (-1920, 0)。
        let origin = (-1920, 0);
        let size = (3840, 1080);
        assert_eq!(
            desktop_rect((-1920, 0, 100, 50), origin, size),
            Ok(Rect { x: 0, y: 0, width: 100, height: 50 })
        );
        assert_eq!(
            desktop_rect((0, 100, 1920, 980), origin, size),
            Ok(Rect { x: 1920, y: 100, width: 1920, height: 980 })
        );
        assert!(desktop_rect((-1921, 0, 10, 10), origin, size).is_err());
        assert!(desktop_rect((1900, 0, 21, 10), origin, size).is_err());
        assert!(desktop_rect((0, 1000, 10, 81), origin, size).is_err());
    }

    const CONTEXT: Context<'static> = Context { settings_path: None, version: "1.2.3" };

    #[test]
    fn help_and_version_write_to_output() {
        let mut out = Vec::new();
        run(&Command::Help, &CONTEXT, &mut out, &mut Vec::new()).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("snap-desk capture"));
        let mut out = Vec::new();
        run(&Command::Version, &CONTEXT, &mut out, &mut Vec::new()).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "snap-desk 1.2.3\n");
    }

    #[test]
    fn ocr_reports_unreadable_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.png");
        std::fs::write(&path, b"not an image").unwrap();
        let command = Command::Ocr {
            source: Source::File(path),
            shot: Shot::default(),
            json: false,
            merge_lines: None,
        };
        let result = run(&command, &CONTEXT, &mut Vec::new(), &mut Vec::new());
        assert!(matches!(result, Err(Error::Failed(ref m)) if m.contains("无法解码图片")), "{result:?}");
    }

    #[test]
    fn crops_image_file_by_region() {
        let image = RgbaImage::from_fn(10, 8, |x, y| image::Rgba([x as u8, y as u8, 0, 255]));
        let cropped = crop(image.clone(), Some((2, 3, 4, 5))).unwrap();
        assert_eq!(cropped.dimensions(), (4, 5));
        assert_eq!(cropped.get_pixel(0, 0), &image::Rgba([2, 3, 0, 255]));
        assert!(crop(image, Some((8, 0, 4, 1))).is_err());
    }
}
