//! sigmaos-tools-reel — screen recording editor CLI.
//!
//! Builds render plans (ffmpeg filter graphs) from screen/camera/audio
//! clips, emits timeline summaries, and generates auto-zoom keyframes
//! from cursor activity. Does not invoke ffmpeg itself — it produces
//! the plan a renderer (or `ffmpeg -filter_complex_script`) consumes.

use sigmaos_tools_reel::{
    auto_zoom, plan_render, summary_json, AudioClip, CameraPosition, Clip, ClipKind,
    RenderSettings, Timeline, TrackKind, VideoClip, ZoomKeyframe,
};
use std::env;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "\
sigmaos-tools-reel — screen recording editor (render-plan front-end)

USAGE:
  sigmaos-tools-reel plan <screen> [camera] [audio] -o <out> [options]
  sigmaos-tools-reel summary <screen> [camera] [audio]
  sigmaos-tools-reel autozoom <activity.csv> [--level Z]

PLAN OPTIONS:
  -o, --output <file>     Output file (default: out.mp4)
  --width <px>            Output width (default: 1920)
  --height <px>           Output height (default: 1080)
  --fps <n>               Output fps (default: 60)
  --duration <sec>        Clip duration (default: 30)
  --in-point <sec>        Source in-point (default: 0)
  --no-camera             Omit camera bubble overlay
  --camera-pos <corner>   top-left|top-right|bottom-left|bottom-right
  --zoom <t:cx,cy,z>      Zoom keyframe, e.g. 5.0:0.5,0.4,2.0 (repeatable)
  --json                  Print the plan as JSON-ish summary

SUMMARY prints the timeline summary JSON for the given clips.
AUTOZOOM reads CSV lines 'time,x,y' (normalized coords) and prints
zoom keyframes as 'time cx cy zoom' rows.
";

#[derive(Default)]
struct PlanOpts {
    output: String,
    width: u32,
    height: u32,
    fps: u32,
    duration: f64,
    in_point: f64,
    camera: bool,
    camera_pos: Option<CameraPosition>,
    zooms: Vec<ZoomKeyframe>,
    json: bool,
    level: f64,
}

fn parse_f64(s: &str, what: &str) -> Result<f64, String> {
    s.parse::<f64>()
        .map_err(|_| format!("invalid {what}: {s:?}"))
}

fn parse_u32(s: &str, what: &str) -> Result<u32, String> {
    s.parse::<u32>()
        .map_err(|_| format!("invalid {what}: {s:?}"))
}

/// Parse `--zoom t:cx,cy,z`.
fn parse_zoom(s: &str) -> Result<ZoomKeyframe, String> {
    let (t, rest) = s
        .split_once(':')
        .ok_or_else(|| format!("--zoom expects t:cx,cy,z, got {s:?}"))?;
    let parts: Vec<&str> = rest.split(',').collect();
    if parts.len() != 3 {
        return Err(format!("--zoom expects t:cx,cy,z, got {s:?}"));
    }
    Ok(ZoomKeyframe {
        time: parse_f64(t, "zoom time")?,
        region: sigmaos_tools_reel::ZoomRegion {
            cx: parse_f64(parts[0], "zoom cx")?,
            cy: parse_f64(parts[1], "zoom cy")?,
            zoom: parse_f64(parts[2], "zoom level")?,
        },
        transition: 0.4,
    })
}

fn parse_args(args: &[String]) -> Result<(String, Vec<String>, PlanOpts), String> {
    if args.is_empty() {
        return Err("missing subcommand".into());
    }
    let cmd = args[0].clone();
    let mut pos: Vec<String> = Vec::new();
    let mut o = PlanOpts {
        output: "out.mp4".into(),
        width: 1920,
        height: 1080,
        fps: 60,
        duration: 30.0,
        in_point: 0.0,
        camera: true,
        camera_pos: None,
        zooms: Vec::new(),
        json: false,
        level: 2.0,
    };
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        let val = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("{a} requires a value"))
        };
        match a.as_str() {
            "-o" | "--output" => o.output = val(&mut i)?,
            "--width" => o.width = parse_u32(&val(&mut i)?, "width")?,
            "--height" => o.height = parse_u32(&val(&mut i)?, "height")?,
            "--fps" => o.fps = parse_u32(&val(&mut i)?, "fps")?,
            "--duration" => o.duration = parse_f64(&val(&mut i)?, "duration")?,
            "--in-point" => o.in_point = parse_f64(&val(&mut i)?, "in-point")?,
            "--no-camera" => o.camera = false,
            "--camera-pos" => {
                o.camera_pos = Some(match val(&mut i)?.as_str() {
                    "top-left" => CameraPosition::TopLeft,
                    "top-right" => CameraPosition::TopRight,
                    "bottom-left" => CameraPosition::BottomLeft,
                    "bottom-right" => CameraPosition::BottomRight,
                    other => return Err(format!("unknown camera position: {other}")),
                })
            }
            "--zoom" => o.zooms.push(parse_zoom(&val(&mut i)?)?),
            "--level" => o.level = parse_f64(&val(&mut i)?, "level")?,
            "--json" => o.json = true,
            "-h" | "--help" => return Err(String::new()),
            _ if a.starts_with('-') => return Err(format!("unknown option: {a}")),
            _ => pos.push(a.clone()),
        }
        i += 1;
    }
    Ok((cmd, pos, o))
}

fn build_timeline(pos: &[String], o: &PlanOpts) -> Result<Timeline, String> {
    let screen = pos
        .first()
        .ok_or_else(|| "plan/summary require a screen recording file".to_string())?;
    for p in pos {
        if !Path::new(p).exists() {
            return Err(format!("input file not found: {p}"));
        }
    }
    let mut tl = Timeline::new();
    tl.add_clip(
        TrackKind::Screen,
        Clip::Video(VideoClip {
            id: 1,
            source: screen.clone(),
            start: 0.0,
            duration: o.duration,
            in_point: o.in_point,
            kind: ClipKind::Screen,
            volume: 1.0,
        }),
    )
    .map_err(|e| e.to_string())?;
    if pos.len() > 1 {
        tl.add_clip(
            TrackKind::Camera,
            Clip::Video(VideoClip {
                id: 2,
                source: pos[1].clone(),
                start: 0.0,
                duration: o.duration,
                in_point: o.in_point,
                kind: ClipKind::Camera,
                volume: 0.0,
            }),
        )
        .map_err(|e| e.to_string())?;
    }
    if pos.len() > 2 {
        tl.add_clip(
            TrackKind::Audio,
            Clip::Audio(AudioClip {
                id: 3,
                source: pos[2].clone(),
                start: 0.0,
                duration: o.duration,
                volume: 1.0,
            }),
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(tl)
}

fn cmd_plan(pos: &[String], o: &PlanOpts) -> Result<(), String> {
    let tl = build_timeline(pos, o)?;
    let mut settings = RenderSettings {
        width: o.width,
        height: o.height,
        fps: o.fps,
        zoom_keyframes: o.zooms.clone(),
        ..RenderSettings::default()
    };
    if let Some(p) = o.camera_pos {
        settings.camera.position = p;
    }
    if !o.camera {
        settings.camera.visible = false;
    }
    let plan = plan_render(&tl, &settings, &o.output).map_err(|e| e.to_string())?;
    if o.json {
        println!(
            "{{\"output\":{:?},\"inputs\":{:?},\"summary\":{:?}}}",
            plan.output, plan.inputs, plan.summary
        );
    } else {
        println!("sigmaos-tools-reel: {}", plan.summary);
        println!("output: {}", plan.output);
        println!("inputs: {:?}", plan.inputs);
        println!("filter: {}", plan.filter_graph);
        println!(
            "run: ffmpeg -filter_complex_script <(echo '{}') ...",
            plan.filter_graph
        );
    }
    Ok(())
}

fn cmd_summary(pos: &[String], o: &PlanOpts) -> Result<(), String> {
    let tl = build_timeline(pos, o)?;
    println!("{}", summary_json(&tl));
    Ok(())
}

fn cmd_autozoom(pos: &[String], level: f64) -> Result<(), String> {
    let path = pos
        .first()
        .ok_or_else(|| "autozoom requires an activity CSV file".to_string())?;
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let mut activity = Vec::new();
    for (n, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 3 {
            return Err(format!("line {}: expected 'time,x,y'", n + 1));
        }
        activity.push((
            parse_f64(cols[0], "time")?,
            parse_f64(cols[1], "x")?,
            parse_f64(cols[2], "y")?,
        ));
    }
    if activity.is_empty() {
        return Err("activity CSV is empty".into());
    }
    for kf in auto_zoom(&activity, level) {
        println!(
            "{:.3} {:.3} {:.3} {:.2}",
            kf.time, kf.region.cx, kf.region.cy, kf.region.zoom
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let parsed = match parse_args(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("sigmaos-tools-reel: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let (cmd, pos, o) = parsed;
    let result = match cmd.as_str() {
        "plan" => cmd_plan(&pos, &o),
        "summary" => cmd_summary(&pos, &o),
        "autozoom" => cmd_autozoom(&pos, o.level),
        other => Err(format!("unknown subcommand: {other}\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sigmaos-tools-reel: {e}");
            ExitCode::FAILURE
        }
    }
}
