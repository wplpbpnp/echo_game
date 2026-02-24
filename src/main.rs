use std::f32::consts::TAU;
use std::fs;

use macroquad::prelude::*;
use rodio::{OutputStream, OutputStreamBuilder, Sink, buffer::SamplesBuffer};

const SPEED_OF_SOUND: f32 = 343.0;
const BOX_HALF_EXTENT: f32 = 18.0;
const PLAYER_RADIUS: f32 = 0.6;
const TARGET_RADIUS: f32 = 1.0;
const PLAYER_MOVE_SPEED: f32 = 9.0;
const PLAYER_TURN_SPEED: f32 = 1.9;
const AIM_STEER_GAIN: f32 = 0.0105;
const AIM_PIXELS_PER_RAD: f32 = 250.0;
const AIM_MAX_OFFSET_FACTOR: f32 = 0.38;
const DOPPLER_EXAGGERATION: f32 = 5.0;
const TARGET_SPEED: f32 = 3.5;
const PULSE_COOLDOWN: f32 = 0.18;
const SAMPLE_RATE: u32 = 48_000;
const ITD_MAX_S: f32 = 0.00063;
const ILD_MAX_DB: f32 = 12.0;
const HRTF_HF_CUTOFF_HZ: f32 = 1900.0;
const HRTF_CLICK_DUR_S: f32 = 0.012;
const HRTF_CLICK_MIX: f32 = 0.42;
const TRACE_RAY_COUNT: usize = 160;
const TRACE_MAX_BOUNCES: usize = 3;
const TRACE_EPS: f32 = 1e-3;
const TRACE_MAX_PATH: f32 = BOX_HALF_EXTENT * 8.0;
const TRACE_TARGET_REFLECTIVITY: f32 = 0.72;
const TRACE_WALL_REFLECTIVITY: f32 = 0.82;
const LOCK_CONE_DEG: f32 = 7.0;
const LOCK_STRONG_CONE_DEG: f32 = 2.0;
const GUIDE_DEADZONE: f32 = 0.035;
const REPLAY_MAX_FRAMES: usize = 18_000;

const HRTF_PROFILE_FILENAME: &str = "echo_game_hrtf_profile.txt";

#[derive(Clone, Copy, PartialEq, Eq)]
enum GameMode {
    Playing,
    Won,
    Calibrating,
    Replay,
}

const CTRL_W: u16 = 1 << 0;
const CTRL_S: u16 = 1 << 1;
const CTRL_LEFT: u16 = 1 << 2;
const CTRL_RIGHT: u16 = 1 << 3;
const CTRL_UP: u16 = 1 << 4;
const CTRL_DOWN: u16 = 1 << 5;
const CTRL_PULSE: u16 = 1 << 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalibrationStage {
    LeftRight,
    FrontBack,
    UpDown,
    Done,
}

#[derive(Clone, Copy)]
struct HrtfProfile {
    itd_scale: f32,
    ild_scale: f32,
    back_damping: f32,
    elevation_tilt: f32,
}

#[derive(Clone)]
struct CalibrationState {
    stage: CalibrationStage,
    trial: u32,
    score_sum: f32,
    cant_tell_count: u32,
    cant_tell_streak: u32,
    wrong_streak: u32,
    current_sign: i8,
    cue_ready: bool,
    last_truth: Option<i8>,
    last_answer: Option<i8>,
    recent_outcomes: Vec<i8>,
}

#[derive(Clone, Copy)]
struct Echo {
    delay_s: f32,
    duration_s: f32,
    amp: f32,
    pan: f32,
    dir_listener: Vec3,
    freq_start: f32,
    freq_end: f32,
    fm_hz: f32,
    fm_depth: f32,
}

#[derive(Clone)]
struct ReplayFrame {
    dt: f32,
    player: Pose,
    target_pos: Vec3,
    target_vel: Vec3,
    controls: u16,
    pulse_echoes: Vec<Echo>,
}

#[derive(Clone, Copy)]
struct Pose {
    pos: Vec3,
    yaw: f32,
    pitch: f32,
}

struct Game {
    mode: GameMode,
    player: Pose,
    player_vel: Vec3,
    target_pos: Vec3,
    target_vel: Vec3,
    pulses_fired: u32,
    time_since_last_pulse: f32,
    visual_feedback: bool,
    orientation_hud: bool,
    debug_render: bool,
    direct_only: bool,
    target_frozen: bool,
    guidance_only: bool,
    hrtf_profile: HrtfProfile,
    calibration: CalibrationState,
    calibration_notice_timer: f32,
    recording: Vec<ReplayFrame>,
    replay_frames: Vec<ReplayFrame>,
    replay_index: usize,
    replay_accum: f32,
    last_echoes: Vec<Echo>,
    last_mouse_pos: Option<Vec2>,
    aim_offset: Vec2,
}

struct Audio {
    stream: OutputStream,
}

impl Audio {
    fn new() -> Result<Self, String> {
        let stream = OutputStreamBuilder::open_default_stream()
            .map_err(|e| format!("audio output init failed: {e}"))?;
        Ok(Self { stream })
    }

    fn play_echoes(&self, echoes: &[Echo], profile: HrtfProfile) {
        if echoes.is_empty() {
            return;
        }

        let samples = synthesize_echoes(echoes, SAMPLE_RATE, profile);
        if samples.is_empty() {
            return;
        }

        let sink = Sink::connect_new(self.stream.mixer());
        let source = SamplesBuffer::new(2, SAMPLE_RATE, samples);
        sink.append(source);
        sink.detach();
    }
}

fn default_hrtf_profile() -> HrtfProfile {
    HrtfProfile {
        itd_scale: 1.0,
        ild_scale: 1.0,
        back_damping: 0.22,
        elevation_tilt: 0.14,
    }
}

fn profile_path_next_to_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join(HRTF_PROFILE_FILENAME))
}

fn profile_candidate_paths() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = profile_path_next_to_exe() {
        out.push(p);
    }
    if let Ok(cwd) = std::env::current_dir() {
        out.push(cwd.join(HRTF_PROFILE_FILENAME));
    }
    out
}

fn save_hrtf_profile(profile: HrtfProfile) -> Result<(), String> {
    let data = format!(
        "itd_scale={:.6}\nild_scale={:.6}\nback_damping={:.6}\nelevation_tilt={:.6}\n",
        profile.itd_scale, profile.ild_scale, profile.back_damping, profile.elevation_tilt
    );
    let mut wrote_any = false;
    let mut last_err = None;
    for path in profile_candidate_paths() {
        match fs::write(&path, &data) {
            Ok(()) => {
                wrote_any = true;
            }
            Err(e) => last_err = Some(format!("failed to write {}: {e}", path.display())),
        }
    }
    if wrote_any {
        Ok(())
    } else {
        Err(last_err.unwrap_or_else(|| "no writable profile path found".to_string()))
    }
}

fn load_hrtf_profile() -> Option<HrtfProfile> {
    for path in profile_candidate_paths() {
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let mut p = default_hrtf_profile();
        let mut saw_any = false;
        for line in raw.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let Ok(val) = v.trim().parse::<f32>() else {
                continue;
            };
            match k.trim() {
                "itd_scale" => {
                    p.itd_scale = val.clamp(0.8, 2.8);
                    saw_any = true;
                }
                "ild_scale" => {
                    p.ild_scale = val.clamp(0.8, 2.8);
                    saw_any = true;
                }
                "back_damping" => {
                    p.back_damping = val.clamp(0.1, 0.95);
                    saw_any = true;
                }
                "elevation_tilt" => {
                    p.elevation_tilt = val.clamp(0.08, 1.1);
                    saw_any = true;
                }
                _ => {}
            }
        }
        if saw_any {
            return Some(p);
        }
    }
    None
}

fn default_calibration_state() -> CalibrationState {
    CalibrationState {
        stage: CalibrationStage::LeftRight,
        trial: 0,
        score_sum: 0.0,
        cant_tell_count: 0,
        cant_tell_streak: 0,
        wrong_streak: 0,
        current_sign: 1,
        cue_ready: false,
        last_truth: None,
        last_answer: None,
        recent_outcomes: Vec::new(),
    }
}

fn random_sign() -> i8 {
    if rand::gen_range(0, 2) == 0 { -1 } else { 1 }
}

fn calibration_label(stage: CalibrationStage) -> &'static str {
    match stage {
        CalibrationStage::LeftRight => "Left/Right",
        CalibrationStage::FrontBack => "Front/Back",
        CalibrationStage::UpDown => "Up/Down",
        CalibrationStage::Done => "Complete",
    }
}

fn calibration_dir_label(stage: CalibrationStage, sign: i8) -> &'static str {
    match stage {
        CalibrationStage::LeftRight => {
            if sign < 0 {
                "LEFT"
            } else {
                "RIGHT"
            }
        }
        CalibrationStage::FrontBack => {
            if sign > 0 {
                "FRONT"
            } else {
                "BACK"
            }
        }
        CalibrationStage::UpDown => {
            if sign > 0 {
                "UP"
            } else {
                "DOWN"
            }
        }
        CalibrationStage::Done => "N/A",
    }
}

fn calibration_trial_dir(stage: CalibrationStage, sign: i8, emphasis: f32) -> Vec3 {
    let s = sign as f32;
    let e = emphasis.clamp(0.0, 1.0);
    match stage {
        CalibrationStage::LeftRight => {
            let z = 0.28 - 0.18 * e;
            vec3(s, rand::gen_range(-0.08, 0.08), z).normalize()
        }
        CalibrationStage::FrontBack => vec3(
            rand::gen_range(-0.28 + 0.18 * e, 0.28 - 0.18 * e),
            rand::gen_range(-0.1 + 0.06 * e, 0.1 - 0.06 * e),
            s,
        )
        .normalize(),
        CalibrationStage::UpDown => {
            let z = 0.55 - 0.22 * e;
            vec3(
                rand::gen_range(-0.2 + 0.12 * e, 0.2 - 0.12 * e),
                s * 0.92,
                z,
            )
            .normalize()
        }
        CalibrationStage::Done => vec3(0.0, 0.0, 1.0),
    }
}

fn play_calibration_cue(audio: &Audio, game: &Game) {
    if game.calibration.stage == CalibrationStage::Done {
        return;
    }
    let streak = game.calibration.cant_tell_streak as f32;
    let emphasis = (streak * 0.22).clamp(0.0, 1.0);
    let d = calibration_trial_dir(
        game.calibration.stage,
        game.calibration.current_sign,
        emphasis,
    );
    let mut profile = game.hrtf_profile;
    let boost = (1.0 + 0.2 * streak).clamp(1.0, 2.6);
    match game.calibration.stage {
        CalibrationStage::LeftRight => {
            profile.itd_scale = (profile.itd_scale * boost).clamp(0.8, 2.8);
            profile.ild_scale = (profile.ild_scale * (1.0 + 0.16 * streak)).clamp(0.8, 2.8);
        }
        CalibrationStage::FrontBack => {
            profile.back_damping = (profile.back_damping + 0.1 * streak).clamp(0.1, 0.95);
        }
        CalibrationStage::UpDown => {
            profile.elevation_tilt = (profile.elevation_tilt + 0.1 * streak).clamp(0.08, 1.1);
        }
        CalibrationStage::Done => {}
    }
    let cue = Echo {
        delay_s: 0.02,
        duration_s: 0.22,
        amp: (0.62 + 0.03 * streak).clamp(0.55, 0.9),
        pan: d.x.clamp(-1.0, 1.0),
        dir_listener: d,
        freq_start: 980.0,
        freq_end: 700.0,
        fm_hz: 22.0 + 18.0 * d.y.abs(),
        fm_depth: 0.6 + 0.8 * (1.0 - d.z.abs()),
    };
    audio.play_echoes(&[cue], profile);
}

fn apply_stage_tuning(profile: &mut HrtfProfile, stage: CalibrationStage, accuracy: f32) {
    let deficit = (0.8 - accuracy).clamp(0.0, 0.7);
    match stage {
        CalibrationStage::LeftRight => {
            let target_itd = (1.0 + deficit * 1.8).clamp(0.8, 2.2);
            let target_ild = (1.0 + deficit * 1.6).clamp(0.8, 2.2);
            let blended_itd = (profile.itd_scale * 0.75 + target_itd * 0.25).clamp(0.8, 2.8);
            let blended_ild = (profile.ild_scale * 0.75 + target_ild * 0.25).clamp(0.8, 2.8);
            profile.itd_scale = profile.itd_scale.max(blended_itd);
            profile.ild_scale = profile.ild_scale.max(blended_ild);
        }
        CalibrationStage::FrontBack => {
            let target = (0.22 + deficit * 0.9).clamp(0.1, 0.95);
            let blended = (profile.back_damping * 0.75 + target * 0.25).clamp(0.1, 0.95);
            profile.back_damping = profile.back_damping.max(blended);
        }
        CalibrationStage::UpDown => {
            let target = (0.14 + deficit * 0.85).clamp(0.08, 1.1);
            let blended = (profile.elevation_tilt * 0.75 + target * 0.25).clamp(0.08, 1.1);
            profile.elevation_tilt = profile.elevation_tilt.max(blended);
        }
        CalibrationStage::Done => {}
    }
}

fn apply_online_cant_tell_nudge(profile: &mut HrtfProfile, stage: CalibrationStage, streak: u32) {
    let s = streak as f32;
    match stage {
        CalibrationStage::LeftRight => {
            profile.itd_scale = (profile.itd_scale + 0.08 + 0.04 * s).clamp(0.8, 2.8);
            profile.ild_scale = (profile.ild_scale + 0.06 + 0.03 * s).clamp(0.8, 2.8);
        }
        CalibrationStage::FrontBack => {
            profile.back_damping = (profile.back_damping + 0.045 + 0.025 * s).clamp(0.1, 0.95);
        }
        CalibrationStage::UpDown => {
            profile.elevation_tilt = (profile.elevation_tilt + 0.045 + 0.02 * s).clamp(0.08, 1.1);
        }
        CalibrationStage::Done => {}
    }
}

fn apply_online_incorrect_nudge(profile: &mut HrtfProfile, stage: CalibrationStage, streak: u32) {
    let s = streak as f32;
    match stage {
        CalibrationStage::LeftRight => {
            profile.itd_scale = (profile.itd_scale + 0.05 + 0.025 * s).clamp(0.8, 2.8);
            profile.ild_scale = (profile.ild_scale + 0.04 + 0.02 * s).clamp(0.8, 2.8);
        }
        CalibrationStage::FrontBack => {
            profile.back_damping = (profile.back_damping + 0.03 + 0.018 * s).clamp(0.1, 0.95);
        }
        CalibrationStage::UpDown => {
            profile.elevation_tilt = (profile.elevation_tilt + 0.03 + 0.016 * s).clamp(0.08, 1.1);
        }
        CalibrationStage::Done => {}
    }
}

fn calibration_score_stats(cal: &CalibrationState) -> (f32, f32, f32) {
    if cal.trial == 0 {
        return (0.5, 0.0, 1.0);
    }
    let n = cal.trial as f32;
    let p = (cal.score_sum / n).clamp(0.001, 0.999);
    let se = (p * (1.0 - p) / n).sqrt();
    let z = 1.96;
    let lo = (p - z * se).clamp(0.0, 1.0);
    let hi = (p + z * se).clamp(0.0, 1.0);
    (p, lo, hi)
}

fn recent_correct_count(cal: &CalibrationState) -> usize {
    cal.recent_outcomes.iter().filter(|&&v| v == 1).count()
}

fn clamp_inside_box(pos: Vec3, radius: f32) -> Vec3 {
    let m = BOX_HALF_EXTENT - radius;
    vec3(pos.x.clamp(-m, m), pos.y.clamp(-m, m), pos.z.clamp(-m, m))
}

fn random_unit_vector() -> Vec3 {
    loop {
        let p = vec3(
            rand::gen_range(-1.0, 1.0),
            rand::gen_range(-1.0, 1.0),
            rand::gen_range(-1.0, 1.0),
        );
        let l = p.length();
        if l > 1e-3 {
            return p / l;
        }
    }
}

fn spawn_target() -> (Vec3, Vec3) {
    let margin = TARGET_RADIUS + 1.5;
    let pos = vec3(
        rand::gen_range(-BOX_HALF_EXTENT + margin, BOX_HALF_EXTENT - margin),
        rand::gen_range(-BOX_HALF_EXTENT + margin, BOX_HALF_EXTENT - margin),
        rand::gen_range(-BOX_HALF_EXTENT + margin, BOX_HALF_EXTENT - margin),
    );
    let vel = random_unit_vector() * TARGET_SPEED;
    (pos, vel)
}

fn reset_game(
    visual_feedback: bool,
    orientation_hud: bool,
    debug_render: bool,
    direct_only: bool,
    hrtf_profile: HrtfProfile,
) -> Game {
    let (target_pos, target_vel) = spawn_target();
    Game {
        mode: GameMode::Playing,
        player: Pose {
            pos: vec3(0.0, 0.0, 0.0),
            yaw: 0.0,
            pitch: 0.0,
        },
        player_vel: Vec3::ZERO,
        target_pos,
        target_vel,
        pulses_fired: 0,
        time_since_last_pulse: PULSE_COOLDOWN,
        visual_feedback,
        orientation_hud,
        debug_render,
        direct_only,
        target_frozen: false,
        guidance_only: false,
        hrtf_profile,
        calibration: default_calibration_state(),
        calibration_notice_timer: 0.0,
        recording: Vec::new(),
        replay_frames: Vec::new(),
        replay_index: 0,
        replay_accum: 0.0,
        last_echoes: Vec::new(),
        last_mouse_pos: None,
        aim_offset: Vec2::ZERO,
    }
}

fn current_control_bits() -> u16 {
    let mut bits = 0u16;
    if is_key_down(KeyCode::W) {
        bits |= CTRL_W;
    }
    if is_key_down(KeyCode::S) {
        bits |= CTRL_S;
    }
    if is_key_down(KeyCode::Left) {
        bits |= CTRL_LEFT;
    }
    if is_key_down(KeyCode::Right) {
        bits |= CTRL_RIGHT;
    }
    if is_key_down(KeyCode::Up) {
        bits |= CTRL_UP;
    }
    if is_key_down(KeyCode::Down) {
        bits |= CTRL_DOWN;
    }
    if is_key_down(KeyCode::Space) {
        bits |= CTRL_PULSE;
    }
    bits
}

fn controls_to_text(bits: u16) -> String {
    let mut parts = Vec::new();
    if bits & CTRL_W != 0 {
        parts.push("W");
    }
    if bits & CTRL_S != 0 {
        parts.push("S");
    }
    if bits & CTRL_LEFT != 0 {
        parts.push("Left");
    }
    if bits & CTRL_RIGHT != 0 {
        parts.push("Right");
    }
    if bits & CTRL_UP != 0 {
        parts.push("Up");
    }
    if bits & CTRL_DOWN != 0 {
        parts.push("Down");
    }
    if bits & CTRL_PULSE != 0 {
        parts.push("Pulse");
    }
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join("+")
    }
}

fn basis(yaw: f32, pitch: f32) -> (Vec3, Vec3, Vec3) {
    let cp = pitch.cos();
    let sp = pitch.sin();
    let cy = yaw.cos();
    let sy = yaw.sin();

    let forward = vec3(sy * cp, sp, cy * cp).normalize();
    let right = vec3(cy, 0.0, -sy).normalize();
    let up = forward.cross(right).normalize();
    (forward, right, up)
}

fn fibonacci_dir(i: usize, n: usize) -> Vec3 {
    let fi = i as f32 + 0.5;
    let fnn = n as f32;
    let z = 1.0 - 2.0 * fi / fnn;
    let r = (1.0 - z * z).max(0.0).sqrt();
    let phi = TAU * fi * 0.618_033_95;
    vec3(r * phi.cos(), r * phi.sin(), z).normalize()
}

fn reflect(dir: Vec3, normal: Vec3) -> Vec3 {
    (dir - 2.0 * dir.dot(normal) * normal).normalize()
}

fn intersect_target_sphere(origin: Vec3, dir: Vec3, center: Vec3, radius: f32) -> Option<f32> {
    let oc = origin - center;
    let b = oc.dot(dir);
    let c = oc.length_squared() - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let s = disc.sqrt();
    let t0 = -b - s;
    let t1 = -b + s;
    if t0 > TRACE_EPS {
        Some(t0)
    } else if t1 > TRACE_EPS {
        Some(t1)
    } else {
        None
    }
}

fn intersect_box(origin: Vec3, dir: Vec3) -> Option<(f32, Vec3)> {
    let mut best_t = f32::INFINITY;
    let mut best_n = vec3(0.0, 0.0, 0.0);

    let planes = [
        (BOX_HALF_EXTENT, 0usize, vec3(1.0, 0.0, 0.0)),
        (-BOX_HALF_EXTENT, 0usize, vec3(-1.0, 0.0, 0.0)),
        (BOX_HALF_EXTENT, 1usize, vec3(0.0, 1.0, 0.0)),
        (-BOX_HALF_EXTENT, 1usize, vec3(0.0, -1.0, 0.0)),
        (BOX_HALF_EXTENT, 2usize, vec3(0.0, 0.0, 1.0)),
        (-BOX_HALF_EXTENT, 2usize, vec3(0.0, 0.0, -1.0)),
    ];

    for (plane_pos, axis, normal) in planes {
        let d = [dir.x, dir.y, dir.z][axis];
        if d.abs() < 1e-6 {
            continue;
        }
        let o = [origin.x, origin.y, origin.z][axis];
        let t = (plane_pos - o) / d;
        if t <= TRACE_EPS || t >= best_t {
            continue;
        }
        let hit = origin + dir * t;
        if hit.x.abs() <= BOX_HALF_EXTENT + 1e-3
            && hit.y.abs() <= BOX_HALF_EXTENT + 1e-3
            && hit.z.abs() <= BOX_HALF_EXTENT + 1e-3
        {
            best_t = t;
            best_n = normal;
        }
    }

    if best_t.is_finite() {
        Some((best_t, best_n))
    } else {
        None
    }
}

fn emit_pulse(game: &Game) -> Vec<Echo> {
    let mut echoes = Vec::new();
    let (forward, right, up) = basis(game.player.yaw, game.player.pitch);
    let mut dirs = Vec::with_capacity(TRACE_RAY_COUNT + 1);

    let to_target = game.target_pos - game.player.pos;
    if to_target.length_squared() > 1e-6 {
        dirs.push(to_target.normalize());
    }
    for i in 0..TRACE_RAY_COUNT {
        dirs.push(fibonacci_dir(i, TRACE_RAY_COUNT));
    }

    if !game.guidance_only {
        for primary_dir in dirs {
            let mut origin = game.player.pos;
            let mut dir = primary_dir.normalize();
            let mut path_len = 0.0f32;
            let mut energy = 1.0f32;

            let dir_listener = vec3(
                primary_dir.dot(right),
                primary_dir.dot(up),
                primary_dir.dot(forward),
            )
            .normalize_or_zero();

            for bounce in 0..TRACE_MAX_BOUNCES {
                let box_hit = intersect_box(origin, dir);
                let tgt_hit = intersect_target_sphere(origin, dir, game.target_pos, TARGET_RADIUS);

                let hit_is_target = match (tgt_hit, box_hit) {
                    (Some(tt), Some((tb, _))) => tt < tb,
                    (Some(_), None) => true,
                    _ => false,
                };

                let (t_hit, normal, is_target) = if hit_is_target {
                    let t = tgt_hit.unwrap_or(0.0);
                    let hit_pt = origin + dir * t;
                    let n = (hit_pt - game.target_pos).normalize_or_zero();
                    (t, n, true)
                } else if let Some((t, n)) = box_hit {
                    (t, n, false)
                } else {
                    break;
                };

                if t_hit <= TRACE_EPS {
                    break;
                }
                path_len += t_hit;
                if path_len > TRACE_MAX_PATH {
                    break;
                }

                let delay = (2.0 * path_len) / SPEED_OF_SOUND;
                let pan = dir_listener.x.clamp(-1.0, 1.0);
                let dist_att = 1.0 / (1.0 + path_len * path_len * 0.06);

                if is_target {
                    let incident_dir = dir.normalize_or_zero();
                    let relative_radial_v = (game.target_vel - game.player_vel).dot(incident_dir);
                    let exaggerated_vr = (relative_radial_v * DOPPLER_EXAGGERATION)
                        .clamp(-SPEED_OF_SOUND * 0.35, SPEED_OF_SOUND * 0.35);
                    let doppler_ratio = ((SPEED_OF_SOUND - exaggerated_vr)
                        / (SPEED_OF_SOUND + exaggerated_vr))
                        .clamp(0.7, 1.35);
                    let base_amp = (0.9 * energy * dist_att).clamp(0.0, 0.95);
                    echoes.push(Echo {
                        delay_s: delay,
                        duration_s: (0.16 - 0.02 * bounce as f32).clamp(0.08, 0.16),
                        amp: base_amp,
                        pan,
                        dir_listener,
                        freq_start: (1180.0 - 90.0 * bounce as f32) * doppler_ratio,
                        freq_end: (780.0 - 70.0 * bounce as f32) * doppler_ratio,
                        fm_hz: 28.0 + 24.0 * bounce as f32,
                        fm_depth: 0.7 + 0.35 * bounce as f32,
                    });
                    energy *= TRACE_TARGET_REFLECTIVITY;
                } else if !game.direct_only {
                    echoes.push(Echo {
                        delay_s: delay,
                        duration_s: (0.09 - 0.01 * bounce as f32).clamp(0.05, 0.09),
                        amp: (0.28 * energy * dist_att).clamp(0.0, 0.22),
                        pan,
                        dir_listener,
                        freq_start: 520.0 - 45.0 * bounce as f32,
                        freq_end: 410.0 - 35.0 * bounce as f32,
                        fm_hz: 14.0 + 8.0 * bounce as f32,
                        fm_depth: 0.2 + 0.18 * bounce as f32,
                    });
                    energy *= TRACE_WALL_REFLECTIVITY;
                }

                if energy < 0.015 {
                    break;
                }

                let hit_pt = origin + dir * t_hit;
                dir = reflect(dir, normal);
                origin = hit_pt + dir * TRACE_EPS;
            }
        }
    }

    echoes.sort_by(|a, b| b.amp.total_cmp(&a.amp));
    echoes.truncate(if game.direct_only { 32 } else { 96 });

    // Add explicit guidance cues to make crosshair centering learnable.
    let to_target = game.target_pos - game.player.pos;
    if to_target.length_squared() > 1e-6 {
        let dir_to_target = to_target.normalize();
        let dist = to_target.length().max(0.001);
        let dist_gain = 1.0 / (1.0 + dist * dist * 0.06);
        let align = dir_to_target.dot(forward).clamp(-1.0, 1.0);
        let angle_deg = align.acos().to_degrees();
        let h_err = dir_to_target.dot(right).clamp(-1.0, 1.0);
        let v_err = dir_to_target.dot(up).clamp(-1.0, 1.0);

        if angle_deg <= LOCK_CONE_DEG {
            let lock_strength = if angle_deg <= LOCK_STRONG_CONE_DEG {
                1.0
            } else {
                ((LOCK_CONE_DEG - angle_deg) / (LOCK_CONE_DEG - LOCK_STRONG_CONE_DEG))
                    .clamp(0.0, 1.0)
            };
            let lock_freq = 1450.0 + 620.0 * lock_strength;
            echoes.push(Echo {
                delay_s: 0.018,
                duration_s: 0.07,
                amp: (0.52 * dist_gain * (0.3 + 0.7 * lock_strength)).clamp(0.0, 0.7),
                pan: (h_err * 0.2).clamp(-1.0, 1.0),
                dir_listener: vec3(h_err * 0.2, v_err * 0.2, 1.0).normalize_or_zero(),
                freq_start: lock_freq,
                freq_end: lock_freq * 0.94,
                fm_hz: 9.0 + 8.0 * lock_strength,
                fm_depth: 0.15 + 0.1 * lock_strength,
            });
        }

        let h_mag = ((h_err.abs() - GUIDE_DEADZONE) / (1.0 - GUIDE_DEADZONE)).clamp(0.0, 1.0);
        if h_mag > 0.0 {
            let h_ticks = 1 + (h_mag * 3.0).floor() as usize;
            let side = h_err.signum();
            for i in 0..h_ticks {
                let decay = 0.88f32.powi(i as i32);
                echoes.push(Echo {
                    delay_s: 0.012 + i as f32 * 0.018,
                    duration_s: 0.038,
                    amp: (0.24 * dist_gain * (0.25 + 0.75 * h_mag) * decay).clamp(0.0, 0.35),
                    pan: (side * 0.94).clamp(-1.0, 1.0),
                    dir_listener: vec3(side * 0.98, 0.0, 0.2).normalize_or_zero(),
                    freq_start: 940.0,
                    freq_end: 780.0,
                    fm_hz: 12.0,
                    fm_depth: 0.12,
                });
            }
        }

        let v_mag = ((v_err.abs() - GUIDE_DEADZONE) / (1.0 - GUIDE_DEADZONE)).clamp(0.0, 1.0);
        if v_mag > 0.0 {
            let v_ticks = 1 + (v_mag * 3.0).floor() as usize;
            let up_side = v_err.signum();
            for i in 0..v_ticks {
                let decay = 0.88f32.powi(i as i32);
                let (f0, f1) = if up_side >= 0.0 {
                    (1760.0, 1460.0)
                } else {
                    (560.0, 420.0)
                };
                echoes.push(Echo {
                    delay_s: 0.016 + i as f32 * 0.02,
                    duration_s: 0.04,
                    amp: (0.22 * dist_gain * (0.25 + 0.75 * v_mag) * decay).clamp(0.0, 0.32),
                    pan: (h_err * 0.12).clamp(-1.0, 1.0),
                    dir_listener: vec3(h_err * 0.12, up_side * 0.94, 0.25).normalize_or_zero(),
                    freq_start: f0,
                    freq_end: f1,
                    fm_hz: 10.0,
                    fm_depth: 0.12,
                });
            }
        }
    }
    echoes
}

fn synthesize_echoes(echoes: &[Echo], sample_rate: u32, profile: HrtfProfile) -> Vec<f32> {
    let sr = sample_rate as f32;
    let mut total_samples = 0usize;

    for e in echoes {
        let end = ((e.delay_s + e.duration_s + ITD_MAX_S + 0.05) * sr) as usize;
        total_samples = total_samples.max(end);
    }

    if total_samples == 0 {
        return Vec::new();
    }

    let mut out = vec![0.0f32; total_samples * 2];

    for e in echoes {
        let start = (e.delay_s * sr).max(0.0) as usize;
        let len = (e.duration_s * sr).max(1.0) as usize;

        let d = e.dir_listener.normalize_or_zero();
        let x = if d.length_squared() > 1e-6 {
            d.x.clamp(-1.0, 1.0)
        } else {
            e.pan.clamp(-1.0, 1.0)
        };
        let y = d.y.clamp(-1.0, 1.0);
        let z = d.z.clamp(-1.0, 1.0);
        let side = x.abs();
        let frontness = ((z + 1.0) * 0.5).clamp(0.0, 1.0);
        let backness = 1.0 - frontness;
        let elevation_abs = y.abs();

        let itd = ITD_MAX_S * profile.itd_scale * x;
        let left_shift = if itd > 0.0 { (itd * sr) as usize } else { 0 };
        let right_shift = if itd < 0.0 { (-itd * sr) as usize } else { 0 };

        let ild_db = ILD_MAX_DB * profile.ild_scale * side * (0.45 + 0.55 * backness);
        let far_gain = 10.0f32.powf(-ild_db / 20.0);
        let mut left_gain = 1.0;
        let mut right_gain = 1.0;
        if x > 0.0 {
            left_gain *= far_gain;
        } else {
            right_gain *= far_gain;
        }
        // Maintain equal-power baseline with binaural ear-specific shaping on top.
        left_gain *= ((1.0 - x) * 0.5).sqrt();
        right_gain *= ((1.0 + x) * 0.5).sqrt();

        let mut phase = 0.0f32;
        let mut click_phase = 0.0f32;
        let click_freq = 4200.0 + 1800.0 * frontness + 700.0 * elevation_abs;
        let hf_alpha = (-TAU * HRTF_HF_CUTOFF_HZ / sr).exp().clamp(0.0, 0.9999);
        let mut lp_l = 0.0f32;
        let mut lp_r = 0.0f32;
        let ear_asym = 0.24 * x * y;
        let base_hf = 0.45 + 1.05 * frontness + 0.24 * profile.elevation_tilt * y;
        let hf_gain_l =
            (base_hf - ear_asym - 0.22 * profile.back_damping * backness).clamp(0.22, 2.8);
        let hf_gain_r =
            (base_hf + ear_asym - 0.22 * profile.back_damping * backness).clamp(0.22, 2.8);
        let mut noise_state =
            ((start as u32) ^ ((e.freq_start * 37.0) as u32) ^ 0x9E37_79B9).max(1);

        for i in 0..len {
            let idx = start + i;
            if idx >= total_samples {
                break;
            }

            let t = i as f32 / sr;
            let a = i as f32 / len as f32;
            let freq = e.freq_start + (e.freq_end - e.freq_start) * a;
            let fm = (TAU * e.fm_hz * t).sin() * e.fm_depth;
            phase += TAU * freq / sr;

            let env_attack = (i as f32 / (0.02 * sr)).clamp(0.0, 1.0);
            let env_release = ((len - i) as f32 / (0.08 * sr)).clamp(0.0, 1.0);
            let env = env_attack.min(env_release);

            let body = (phase + fm).sin();
            let harmonic = (2.0 * phase + fm * 0.5).sin() * 0.18;
            let mut brightness = (0.35 + 0.65 * frontness) * (0.85 + 0.15 * (1.0 - elevation_abs));
            brightness *= 1.0 - profile.back_damping * backness;
            brightness *= (1.0 + profile.elevation_tilt * y).clamp(0.55, 1.45);
            let mut sample = (body + harmonic * brightness) * env * e.amp;

            // Add a short high-frequency transient to improve elevation/front-back discrimination.
            let click_env = (1.0 - (i as f32 / (HRTF_CLICK_DUR_S * sr)))
                .clamp(0.0, 1.0)
                .powi(2);
            if click_env > 0.0 {
                noise_state ^= noise_state << 13;
                noise_state ^= noise_state >> 17;
                noise_state ^= noise_state << 5;
                let noise = ((noise_state as f32 / u32::MAX as f32) * 2.0 - 1.0) * 0.9;
                let tone = click_phase.sin() * 0.6;
                click_phase += TAU * click_freq / sr;
                sample += (noise + tone) * click_env * HRTF_CLICK_MIX * e.amp;
            }

            let pre_l = sample * left_gain;
            let pre_r = sample * right_gain;

            // Direction-dependent ear filtering (simple pinna-like shaping).
            lp_l = hf_alpha * lp_l + (1.0 - hf_alpha) * pre_l;
            lp_r = hf_alpha * lp_r + (1.0 - hf_alpha) * pre_r;
            let hp_l = pre_l - lp_l;
            let hp_r = pre_r - lp_r;
            let sample_l = lp_l + hp_l * hf_gain_l;
            let sample_r = lp_r + hp_r * hf_gain_r;
            let l_idx = idx + left_shift;
            let r_idx = idx + right_shift;

            if l_idx < total_samples {
                out[l_idx * 2] += sample_l;
            }
            if r_idx < total_samples {
                out[r_idx * 2 + 1] += sample_r;
            }
        }
    }

    for s in &mut out {
        *s = s.clamp(-0.95, 0.95);
    }

    out
}

fn update_target(game: &mut Game, dt: f32) {
    game.target_pos += game.target_vel * dt;
    let lim = BOX_HALF_EXTENT - TARGET_RADIUS;

    if game.target_pos.x > lim {
        game.target_pos.x = lim;
        game.target_vel.x = -game.target_vel.x;
    } else if game.target_pos.x < -lim {
        game.target_pos.x = -lim;
        game.target_vel.x = -game.target_vel.x;
    }

    if game.target_pos.y > lim {
        game.target_pos.y = lim;
        game.target_vel.y = -game.target_vel.y;
    } else if game.target_pos.y < -lim {
        game.target_pos.y = -lim;
        game.target_vel.y = -game.target_vel.y;
    }

    if game.target_pos.z > lim {
        game.target_pos.z = lim;
        game.target_vel.z = -game.target_vel.z;
    } else if game.target_pos.z < -lim {
        game.target_pos.z = -lim;
        game.target_vel.z = -game.target_vel.z;
    }
}

fn draw_hud(game: &Game) {
    let y0 = 30.0;
    let lh = 24.0;

    draw_text(
        "Echolocation Prototype - black room, sound-only search",
        20.0,
        y0,
        26.0,
        LIGHTGRAY,
    );

    match game.mode {
        GameMode::Playing => {
            draw_text(
                "Move: W/S | Mouse aim + Arrow trim",
                20.0,
                y0 + lh,
                22.0,
                GRAY,
            );
            draw_text(
                "Pulse: Space | Visuals: V | HUD: H | Debug: G | Direct-only: T | Guidance-only: J | Freeze target: F | Calibrate: C",
                20.0,
                y0 + 2.0 * lh,
                22.0,
                GRAY,
            );
            draw_text(
                &format!(
                    "Pulses: {} | Visual: {} | HUD: {} | Debug: {} | Direct: {} | GuideOnly: {} | Frozen: {} | Player: ({:.1}, {:.1}, {:.1})",
                    game.pulses_fired,
                    if game.visual_feedback { "on" } else { "off" },
                    if game.orientation_hud { "on" } else { "off" },
                    if game.debug_render { "on" } else { "off" },
                    if game.direct_only { "on" } else { "off" },
                    if game.guidance_only { "on" } else { "off" },
                    if game.target_frozen { "on" } else { "off" },
                    game.player.pos.x,
                    game.player.pos.y,
                    game.player.pos.z
                ),
                20.0,
                y0 + 3.0 * lh,
                22.0,
                DARKGRAY,
            );
        }
        GameMode::Calibrating => {
            let stage = game.calibration.stage;
            draw_text("HRTF Calibration Mode", 20.0, y0 + lh, 30.0, WHITE);
            if stage != CalibrationStage::Done {
                let (mean, lo, hi) = calibration_score_stats(&game.calibration);
                draw_text(
                    &format!(
                        "Stage: {} | Trials: {}",
                        calibration_label(stage),
                        game.calibration.trial
                    ),
                    20.0,
                    y0 + 2.2 * lh,
                    22.0,
                    LIGHTGRAY,
                );
                let prompt = match stage {
                    CalibrationStage::LeftRight => "Press 1=LEFT, 2=RIGHT, 3=CAN'T TELL",
                    CalibrationStage::FrontBack => "Press 1=FRONT, 2=BACK, 3=CAN'T TELL",
                    CalibrationStage::UpDown => "Press 1=UP, 2=DOWN, 3=CAN'T TELL",
                    CalibrationStage::Done => "",
                };
                draw_text(prompt, 20.0, y0 + 3.2 * lh, 22.0, GRAY);
                draw_text(
                    "Press P to play/replay cue. Press Enter for next stage. Press C to exit.",
                    20.0,
                    y0 + 4.2 * lh,
                    22.0,
                    GRAY,
                );
                draw_text(
                    &format!(
                        "Live score {:.0}% (95% CI {:.0}-{:.0}%), can't tell: {}",
                        mean * 100.0,
                        lo * 100.0,
                        hi * 100.0,
                        game.calibration.cant_tell_count
                    ),
                    20.0,
                    y0 + 5.2 * lh,
                    20.0,
                    DARKGRAY,
                );
                draw_text(
                    &format!(
                        "Recent performance: {}/20 correct",
                        recent_correct_count(&game.calibration)
                    ),
                    20.0,
                    y0 + 5.7 * lh,
                    20.0,
                    DARKGRAY,
                );
                if let (Some(truth), Some(ans)) =
                    (game.calibration.last_truth, game.calibration.last_answer)
                {
                    let truth_label = calibration_dir_label(stage, truth);
                    let answer_label = if ans == 0 {
                        "CAN'T TELL"
                    } else {
                        calibration_dir_label(stage, ans)
                    };
                    let verdict = if ans == 0 {
                        "NEUTRAL"
                    } else if ans == truth {
                        "CORRECT"
                    } else {
                        "INCORRECT"
                    };
                    draw_text(
                        &format!(
                            "Last trial: answer={} | correct={} | {}",
                            answer_label, truth_label, verdict
                        ),
                        20.0,
                        y0 + 6.5 * lh,
                        20.0,
                        SKYBLUE,
                    );
                }
            } else {
                draw_text(
                    "Calibration complete. Press C to return.",
                    20.0,
                    y0 + 2.2 * lh,
                    24.0,
                    LIGHTGRAY,
                );
            }
            draw_text(
                &format!(
                    "Profile itd:{:.2} ild:{:.2} back:{:.2} elev:{:.2}",
                    game.hrtf_profile.itd_scale,
                    game.hrtf_profile.ild_scale,
                    game.hrtf_profile.back_damping,
                    game.hrtf_profile.elevation_tilt
                ),
                20.0,
                y0 + 7.4 * lh,
                20.0,
                DARKGRAY,
            );
        }
        GameMode::Won => {
            draw_text("Target captured.", 20.0, y0 + lh, 30.0, WHITE);
            draw_text(
                "Press Y replay, R new target, J guidance-only, or Esc to quit.",
                20.0,
                y0 + 2.2 * lh,
                22.0,
                GRAY,
            );
        }
        GameMode::Replay => {
            draw_text("Replay Mode", 20.0, y0 + lh, 30.0, WHITE);
            draw_text(
                "Watching recorded player controls, target motion, and sonar pings.",
                20.0,
                y0 + 2.2 * lh,
                22.0,
                GRAY,
            );
            draw_text(
                "Press B to return to post-capture screen.",
                20.0,
                y0 + 3.2 * lh,
                22.0,
                GRAY,
            );
            if game.replay_index > 0 && game.replay_index <= game.replay_frames.len() {
                let idx = game.replay_index - 1;
                let bits = game.replay_frames[idx].controls;
                draw_text(
                    &format!(
                        "Replay frame {}/{} | Controls: {}",
                        game.replay_index,
                        game.replay_frames.len(),
                        controls_to_text(bits)
                    ),
                    20.0,
                    y0 + 4.2 * lh,
                    20.0,
                    DARKGRAY,
                );
            }
        }
    }
    if game.calibration_notice_timer > 0.0 {
        draw_text(
            "HRTF profile updated from calibration",
            20.0,
            y0 + 6.4 * lh,
            22.0,
            SKYBLUE,
        );
    }
}

fn world_to_screen(game: &Game, p: Vec3) -> Option<(Vec2, f32)> {
    let (forward, right, up) = basis(game.player.yaw, game.player.pitch);
    let rel = p - game.player.pos;
    let cam_x = rel.dot(right);
    let cam_y = rel.dot(up);
    let cam_z = rel.dot(forward);
    if cam_z <= 0.05 {
        return None;
    }
    let w = screen_width();
    let h = screen_height();
    let focal = 0.5 * h / (65.0_f32.to_radians() * 0.5).tan();
    let sx = 0.5 * w + (cam_x / cam_z) * focal;
    let sy = 0.58 * h - (cam_y / cam_z) * focal;
    Some((vec2(sx, sy), cam_z))
}

fn draw_debug_render(game: &Game) {
    let e = BOX_HALF_EXTENT;
    let corners = [
        vec3(-e, -e, -e),
        vec3(e, -e, -e),
        vec3(e, e, -e),
        vec3(-e, e, -e),
        vec3(-e, -e, e),
        vec3(e, -e, e),
        vec3(e, e, e),
        vec3(-e, e, e),
    ];
    let faces = [
        ([0usize, 1, 2, 3], Color::new(0.08, 0.16, 0.28, 0.22)),
        ([4usize, 5, 6, 7], Color::new(0.08, 0.22, 0.18, 0.22)),
        ([0usize, 4, 7, 3], Color::new(0.20, 0.10, 0.10, 0.20)),
        ([1usize, 5, 6, 2], Color::new(0.10, 0.18, 0.10, 0.20)),
        ([3usize, 2, 6, 7], Color::new(0.16, 0.12, 0.05, 0.20)),
        ([0usize, 1, 5, 4], Color::new(0.05, 0.12, 0.16, 0.20)),
    ];

    let mut draw_faces: Vec<(f32, [Vec2; 4], Color)> = Vec::new();
    for (idx, color) in faces {
        let mut pts = [Vec2::ZERO; 4];
        let mut depth_sum = 0.0;
        let mut visible = true;
        for i in 0..4 {
            if let Some((p, z)) = world_to_screen(game, corners[idx[i]]) {
                pts[i] = p;
                depth_sum += z;
            } else {
                visible = false;
                break;
            }
        }
        if visible {
            draw_faces.push((depth_sum * 0.25, pts, color));
        }
    }
    draw_faces.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, pts, color) in draw_faces {
        draw_triangle(pts[0], pts[1], pts[2], color);
        draw_triangle(pts[0], pts[2], pts[3], color);
        let edge = Color::new(0.3, 0.7, 0.9, 0.55);
        draw_line(pts[0].x, pts[0].y, pts[1].x, pts[1].y, 1.0, edge);
        draw_line(pts[1].x, pts[1].y, pts[2].x, pts[2].y, 1.0, edge);
        draw_line(pts[2].x, pts[2].y, pts[3].x, pts[3].y, 1.0, edge);
        draw_line(pts[3].x, pts[3].y, pts[0].x, pts[0].y, 1.0, edge);
    }

    if let Some((t2, z)) = world_to_screen(game, game.target_pos) {
        let w = screen_height();
        let focal = 0.5 * w / (65.0_f32.to_radians() * 0.5).tan();
        let r = (TARGET_RADIUS / z * focal).clamp(2.0, 40.0);
        draw_circle(t2.x, t2.y, r, Color::new(1.0, 0.2, 0.2, 0.75));
        draw_circle_lines(t2.x, t2.y, r + 1.5, 2.0, Color::new(1.0, 0.6, 0.6, 0.85));
    }
}

fn draw_orientation_hud(game: &Game) {
    let w = screen_width();
    let h = screen_height();
    let cx = w * 0.5;
    let cy = h * 0.58;
    let hud = Color::new(0.2, 1.0, 0.2, 0.45);

    // Center reticle
    draw_circle_lines(cx, cy, 16.0, 2.0, hud);
    draw_line(cx - 28.0, cy, cx - 8.0, cy, 2.0, hud);
    draw_line(cx + 8.0, cy, cx + 28.0, cy, 2.0, hud);
    draw_line(cx, cy - 28.0, cx, cy - 8.0, 2.0, hud);
    draw_line(cx, cy + 8.0, cx, cy + 28.0, 2.0, hud);

    // Aim circle visualization mirrors X when inverted to match perceived mouse direction.
    let draw_aim_offset_x = if game.player.pitch.cos() < 0.0 {
        -game.aim_offset.x
    } else {
        game.aim_offset.x
    };
    let aim_pos = vec2(cx + draw_aim_offset_x, cy + game.aim_offset.y);
    draw_circle_lines(aim_pos.x, aim_pos.y, 10.0, 2.0, hud);
    draw_line(
        aim_pos.x - 14.0,
        aim_pos.y,
        aim_pos.x - 4.0,
        aim_pos.y,
        2.0,
        hud,
    );
    draw_line(
        aim_pos.x + 4.0,
        aim_pos.y,
        aim_pos.x + 14.0,
        aim_pos.y,
        2.0,
        hud,
    );
    draw_line(
        aim_pos.x,
        aim_pos.y - 14.0,
        aim_pos.x,
        aim_pos.y - 4.0,
        2.0,
        hud,
    );
    draw_line(
        aim_pos.x,
        aim_pos.y + 4.0,
        aim_pos.x,
        aim_pos.y + 14.0,
        2.0,
        hud,
    );

    // Heading tapes (top + bottom) that scroll continuously with yaw.
    let mut heading_deg = game.player.yaw.to_degrees();
    while heading_deg < 0.0 {
        heading_deg += 360.0;
    }
    while heading_deg >= 360.0 {
        heading_deg -= 360.0;
    }
    let top_tape_y = 76.0;
    let bottom_tape_y = h - 78.0;
    let tape_half_w = 320.0;
    let px_per_deg_heading = 4.4;
    draw_rectangle_lines(
        cx - tape_half_w,
        top_tape_y - 24.0,
        tape_half_w * 2.0,
        36.0,
        1.0,
        hud,
    );
    draw_rectangle_lines(
        cx - tape_half_w,
        bottom_tape_y - 24.0,
        tape_half_w * 2.0,
        36.0,
        1.0,
        hud,
    );

    let base = (heading_deg / 5.0).floor() * 5.0;
    for k in -40..=40 {
        let world_mark = base + (k as f32) * 5.0;
        let rel = world_mark - heading_deg;
        let x = cx + rel * px_per_deg_heading;
        if x < cx - tape_half_w || x > cx + tape_half_w {
            continue;
        }
        let major = (world_mark as i32).rem_euclid(15) == 0;
        let tick_h = if major { 14.0 } else { 8.0 };
        draw_line(x, top_tape_y - 4.0, x, top_tape_y - 4.0 + tick_h, 2.0, hud);
        draw_line(
            x,
            bottom_tape_y - 4.0,
            x,
            bottom_tape_y - 4.0 + tick_h,
            2.0,
            hud,
        );
    }
    draw_line(cx, top_tape_y - 28.0, cx, top_tape_y + 16.0, 2.0, hud);
    draw_line(cx, bottom_tape_y - 28.0, cx, bottom_tape_y + 16.0, 2.0, hud);

    // Pitch tapes on left + right that scroll with pitch.
    let pitch_deg = game.player.pitch.to_degrees();
    let left_tape_x = 76.0;
    let right_tape_x = w - 76.0;
    let tape_top = 140.0;
    let tape_h = h - 280.0;
    let cy_tape = tape_top + tape_h * 0.5;
    let px_per_deg_pitch = 4.6;
    draw_rectangle_lines(left_tape_x - 18.0, tape_top, 36.0, tape_h, 1.0, hud);
    draw_rectangle_lines(right_tape_x - 18.0, tape_top, 36.0, tape_h, 1.0, hud);

    for mark in -120..=120 {
        if mark % 5 != 0 {
            continue;
        }
        let y = cy_tape + (mark as f32 - pitch_deg) * px_per_deg_pitch;
        if y < tape_top || y > tape_top + tape_h {
            continue;
        }
        let major = mark % 10 == 0;
        let tick_w = if major { 14.0 } else { 8.0 };
        draw_line(
            left_tape_x + 18.0 - tick_w,
            y,
            left_tape_x + 18.0,
            y,
            2.0,
            hud,
        );
        draw_line(
            right_tape_x - 18.0,
            y,
            right_tape_x - 18.0 + tick_w,
            y,
            2.0,
            hud,
        );
    }
    draw_line(
        left_tape_x - 24.0,
        cy_tape,
        left_tape_x + 24.0,
        cy_tape,
        2.0,
        hud,
    );
    draw_line(
        right_tape_x - 24.0,
        cy_tape,
        right_tape_x + 24.0,
        cy_tape,
        2.0,
        hud,
    );

    // Minimal readouts off ribbons.
    draw_text(
        &format!("HDG {:03.0}", heading_deg),
        26.0,
        h - 42.0,
        22.0,
        hud,
    );
    draw_text(
        &format!("PIT {:+05.1}", pitch_deg),
        170.0,
        h - 42.0,
        22.0,
        hud,
    );
}

fn draw_visual_feedback(game: &Game) {
    let panel_x = 20.0;
    let panel_y = 140.0;
    let panel_w = 340.0;
    let panel_h = 340.0;

    draw_rectangle_lines(panel_x, panel_y, panel_w, panel_h, 2.0, DARKGRAY);
    draw_text(
        "Visual feedback (top-down X/Z)",
        panel_x + 10.0,
        panel_y + 24.0,
        22.0,
        GRAY,
    );

    let map_x = panel_x + 20.0;
    let map_y = panel_y + 45.0;
    let map_w = panel_w - 40.0;
    let map_h = 190.0;
    draw_rectangle_lines(map_x, map_y, map_w, map_h, 2.0, GRAY);

    let inverted = game.player.pitch.cos() < 0.0;
    let to_map = |p: Vec3| -> Vec2 {
        let mut nx = (p.x + BOX_HALF_EXTENT) / (2.0 * BOX_HALF_EXTENT);
        if inverted {
            nx = 1.0 - nx;
        }
        let nz = (p.z + BOX_HALF_EXTENT) / (2.0 * BOX_HALF_EXTENT);
        vec2(map_x + nx * map_w, map_y + (1.0 - nz) * map_h)
    };

    let p2 = to_map(game.player.pos);
    let t2 = to_map(game.target_pos);
    let (forward, _, _) = basis(game.player.yaw, game.player.pitch);
    let heading_x = if inverted { -forward.x } else { forward.x };
    let heading = vec2(heading_x, -forward.z).normalize_or_zero() * 26.0;

    draw_circle(p2.x, p2.y, 5.0, GREEN);
    draw_line(p2.x, p2.y, p2.x + heading.x, p2.y + heading.y, 2.0, LIME);
    draw_circle(t2.x, t2.y, 6.0, RED);
    draw_line(p2.x, p2.y, t2.x, t2.y, 1.0, DARKGREEN);

    let dist = game.player.pos.distance(game.target_pos);
    draw_text(
        &format!("Target distance: {:.2}m", dist),
        map_x,
        map_y + map_h + 26.0,
        22.0,
        LIGHTGRAY,
    );

    let chart_x = map_x;
    let chart_y = map_y + map_h + 40.0;
    let chart_w = map_w;
    let chart_h = 80.0;
    draw_rectangle_lines(chart_x, chart_y, chart_w, chart_h, 1.0, GRAY);
    draw_text("Echo timeline", chart_x, chart_y - 6.0, 18.0, GRAY);

    for echo in &game.last_echoes {
        let max_delay = 0.45;
        let x = chart_x + (echo.delay_s / max_delay).clamp(0.0, 1.0) * chart_w;
        let y = chart_y + (0.5 - 0.5 * echo.pan.clamp(-1.0, 1.0)) * chart_h;
        let r = (2.0 + echo.amp * 16.0).clamp(2.0, 8.0);
        draw_circle(x, y, r, SKYBLUE);
    }
}

fn process_player_input(game: &mut Game, dt: f32) {
    let mut yaw_trim = 0.0;
    let mut pitch_delta = 0.0;
    let inverted = game.player.pitch.cos() < 0.0;

    if is_key_down(KeyCode::Left) {
        yaw_trim -= PLAYER_TURN_SPEED * dt;
    }
    if is_key_down(KeyCode::Right) {
        yaw_trim += PLAYER_TURN_SPEED * dt;
    }
    if is_key_down(KeyCode::Down) {
        pitch_delta += PLAYER_TURN_SPEED * dt;
    }
    if is_key_down(KeyCode::Up) {
        pitch_delta -= PLAYER_TURN_SPEED * dt;
    }

    let current_mouse = vec2(mouse_position().0, mouse_position().1);
    let mut mouse_delta = if let Some(last) = game.last_mouse_pos {
        current_mouse - last
    } else {
        vec2(0.0, 0.0)
    };
    game.last_mouse_pos = Some(current_mouse);
    if inverted {
        mouse_delta.x = -mouse_delta.x;
    }

    game.aim_offset += mouse_delta;
    let max_x = screen_width() * AIM_MAX_OFFSET_FACTOR;
    let max_y = screen_height() * AIM_MAX_OFFSET_FACTOR;
    game.aim_offset.x = game.aim_offset.x.clamp(-max_x, max_x);
    game.aim_offset.y = game.aim_offset.y.clamp(-max_y, max_y);

    if inverted {
        yaw_trim = -yaw_trim;
    }

    let yaw_from_aim = game.aim_offset.x * AIM_STEER_GAIN * dt;
    let yaw_delta = yaw_trim + yaw_from_aim;
    pitch_delta -= game.aim_offset.y * AIM_STEER_GAIN * dt;

    game.player.yaw += yaw_delta;
    game.player.pitch += pitch_delta;
    while game.player.pitch > std::f32::consts::PI {
        game.player.pitch -= TAU;
    }
    while game.player.pitch < -std::f32::consts::PI {
        game.player.pitch += TAU;
    }

    // Camera rotation drags the aim point toward center, yielding pointer-chase behavior.
    game.aim_offset.x -= yaw_delta * AIM_PIXELS_PER_RAD;
    game.aim_offset.y += pitch_delta * AIM_PIXELS_PER_RAD;
    game.aim_offset.x = game.aim_offset.x.clamp(-max_x, max_x);
    game.aim_offset.y = game.aim_offset.y.clamp(-max_y, max_y);

    let (forward, _, _) = basis(game.player.yaw, game.player.pitch);

    let mut move_dir = vec3(0.0, 0.0, 0.0);
    if is_key_down(KeyCode::W) {
        move_dir += forward;
    }
    if is_key_down(KeyCode::S) {
        move_dir -= forward;
    }

    let prev_pos = game.player.pos;
    if move_dir.length_squared() > 1e-5 {
        let delta = move_dir.normalize() * PLAYER_MOVE_SPEED * dt;
        game.player.pos = clamp_inside_box(game.player.pos + delta, PLAYER_RADIUS);
    }
    if dt > 1e-5 {
        game.player_vel = (game.player.pos - prev_pos) / dt;
    } else {
        game.player_vel = Vec3::ZERO;
    }
}

fn window_conf() -> Conf {
    Conf {
        window_title: "Echo Game".to_string(),
        window_width: 1000,
        window_height: 560,
        window_resizable: true,
        ..Default::default()
    }
}

#[macroquad::main(window_conf)]
async fn main() {
    let audio = match Audio::new() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return;
        }
    };

    set_cursor_grab(true);
    show_mouse(false);

    let startup_profile = load_hrtf_profile().unwrap_or_else(default_hrtf_profile);
    let mut game = reset_game(false, true, false, false, startup_profile);

    loop {
        let dt = get_frame_time().min(0.05);
        if game.calibration_notice_timer > 0.0 {
            game.calibration_notice_timer = (game.calibration_notice_timer - dt).max(0.0);
        }

        clear_background(BLACK);

        if is_key_pressed(KeyCode::Escape) {
            if let Err(e) = save_hrtf_profile(game.hrtf_profile) {
                eprintln!("{e}");
            }
            set_cursor_grab(false);
            show_mouse(true);
            break;
        }

        if is_key_pressed(KeyCode::V) {
            game.visual_feedback = !game.visual_feedback;
        }
        if is_key_pressed(KeyCode::H) {
            game.orientation_hud = !game.orientation_hud;
        }
        if is_key_pressed(KeyCode::G) {
            game.debug_render = !game.debug_render;
        }
        if is_key_pressed(KeyCode::T) {
            game.direct_only = !game.direct_only;
        }
        if is_key_pressed(KeyCode::J) {
            game.guidance_only = !game.guidance_only;
        }
        if is_key_pressed(KeyCode::F) {
            game.target_frozen = !game.target_frozen;
        }
        if game.mode == GameMode::Won
            && is_key_pressed(KeyCode::Y)
            && !game.replay_frames.is_empty()
        {
            game.mode = GameMode::Replay;
            game.replay_index = 0;
            game.replay_accum = 0.0;
            game.last_echoes.clear();
        }
        if game.mode == GameMode::Replay && is_key_pressed(KeyCode::B) {
            game.mode = GameMode::Won;
        }
        if is_key_pressed(KeyCode::C) {
            match game.mode {
                GameMode::Calibrating => {
                    if let Err(e) = save_hrtf_profile(game.hrtf_profile) {
                        eprintln!("{e}");
                    }
                    game.mode = GameMode::Playing;
                    game.calibration = default_calibration_state();
                }
                _ => {
                    game.mode = GameMode::Calibrating;
                    game.calibration = default_calibration_state();
                    game.calibration.current_sign = random_sign();
                    game.calibration.cue_ready = false;
                }
            }
        }

        match game.mode {
            GameMode::Playing => {
                game.time_since_last_pulse += dt;
                let control_bits = current_control_bits();

                process_player_input(&mut game, dt);
                if !game.target_frozen {
                    update_target(&mut game, dt);
                }

                let mut frame_echoes: Vec<Echo> = Vec::new();
                if is_key_down(KeyCode::Space) && game.time_since_last_pulse >= PULSE_COOLDOWN {
                    let mut pulses_this_frame = 0u8;
                    while game.time_since_last_pulse >= PULSE_COOLDOWN && pulses_this_frame < 4 {
                        game.pulses_fired += 1;
                        game.time_since_last_pulse -= PULSE_COOLDOWN;
                        let echoes = emit_pulse(&game);
                        game.last_echoes = echoes.clone();
                        frame_echoes.extend(echoes.iter().copied());
                        audio.play_echoes(&echoes, game.hrtf_profile);
                        pulses_this_frame += 1;
                    }
                }
                if game.recording.len() < REPLAY_MAX_FRAMES {
                    game.recording.push(ReplayFrame {
                        dt,
                        player: game.player,
                        target_pos: game.target_pos,
                        target_vel: game.target_vel,
                        controls: control_bits,
                        pulse_echoes: frame_echoes,
                    });
                }

                let dist = game.player.pos.distance(game.target_pos);
                if dist <= TARGET_RADIUS + PLAYER_RADIUS {
                    game.replay_frames = game.recording.clone();
                    game.mode = GameMode::Won;
                }
            }
            GameMode::Calibrating => {
                if game.calibration.stage != CalibrationStage::Done {
                    if !game.calibration.cue_ready || is_key_pressed(KeyCode::P) {
                        play_calibration_cue(&audio, &game);
                        game.calibration.cue_ready = true;
                    }

                    let answer = match game.calibration.stage {
                        CalibrationStage::LeftRight => {
                            if is_key_pressed(KeyCode::Key1) {
                                Some(-1)
                            } else if is_key_pressed(KeyCode::Key2) {
                                Some(1)
                            } else if is_key_pressed(KeyCode::Key3) {
                                Some(0)
                            } else {
                                None
                            }
                        }
                        CalibrationStage::FrontBack => {
                            if is_key_pressed(KeyCode::Key1) {
                                Some(1)
                            } else if is_key_pressed(KeyCode::Key2) {
                                Some(-1)
                            } else if is_key_pressed(KeyCode::Key3) {
                                Some(0)
                            } else {
                                None
                            }
                        }
                        CalibrationStage::UpDown => {
                            if is_key_pressed(KeyCode::Key1) {
                                Some(1)
                            } else if is_key_pressed(KeyCode::Key2) {
                                Some(-1)
                            } else if is_key_pressed(KeyCode::Key3) {
                                Some(0)
                            } else {
                                None
                            }
                        }
                        CalibrationStage::Done => None,
                    };

                    if let Some(ans) = answer {
                        let truth = game.calibration.current_sign;
                        game.calibration.last_truth = Some(truth);
                        game.calibration.last_answer = Some(ans);

                        let outcome = if ans == 0 {
                            -1
                        } else if ans == truth {
                            1
                        } else {
                            0
                        };
                        game.calibration.recent_outcomes.push(outcome);
                        if game.calibration.recent_outcomes.len() > 20 {
                            game.calibration.recent_outcomes.remove(0);
                        }

                        if ans == 0 {
                            game.calibration.score_sum += 0.5;
                            game.calibration.cant_tell_count += 1;
                            game.calibration.cant_tell_streak += 1;
                            game.calibration.wrong_streak = 0;
                            apply_online_cant_tell_nudge(
                                &mut game.hrtf_profile,
                                game.calibration.stage,
                                game.calibration.cant_tell_streak,
                            );
                        } else if ans == truth {
                            game.calibration.score_sum += 1.0;
                            game.calibration.cant_tell_streak = 0;
                            game.calibration.wrong_streak = 0;
                        } else {
                            game.calibration.cant_tell_streak = 0;
                            game.calibration.wrong_streak += 1;
                            apply_online_incorrect_nudge(
                                &mut game.hrtf_profile,
                                game.calibration.stage,
                                game.calibration.wrong_streak,
                            );
                        }
                        game.calibration.trial += 1;
                        game.calibration.cue_ready = false;
                        if let Err(e) = save_hrtf_profile(game.hrtf_profile) {
                            eprintln!("{e}");
                        }
                        if ans != 0 {
                            game.calibration.current_sign = random_sign();
                        }
                    }

                    if is_key_pressed(KeyCode::Enter) && game.calibration.trial > 0 {
                        let (acc, _, _) = calibration_score_stats(&game.calibration);
                        apply_stage_tuning(&mut game.hrtf_profile, game.calibration.stage, acc);
                        if let Err(e) = save_hrtf_profile(game.hrtf_profile) {
                            eprintln!("{e}");
                        }
                        game.calibration.stage = match game.calibration.stage {
                            CalibrationStage::LeftRight => CalibrationStage::FrontBack,
                            CalibrationStage::FrontBack => CalibrationStage::UpDown,
                            CalibrationStage::UpDown => CalibrationStage::Done,
                            CalibrationStage::Done => CalibrationStage::Done,
                        };
                        game.calibration.trial = 0;
                        game.calibration.score_sum = 0.0;
                        game.calibration.cant_tell_count = 0;
                        game.calibration.cant_tell_streak = 0;
                        game.calibration.wrong_streak = 0;
                        game.calibration.current_sign = random_sign();
                        game.calibration.cue_ready = false;
                        game.calibration.last_truth = None;
                        game.calibration.last_answer = None;
                        game.calibration.recent_outcomes.clear();
                        if game.calibration.stage == CalibrationStage::Done {
                            game.calibration_notice_timer = 4.0;
                            game.mode = GameMode::Playing;
                            game.calibration = default_calibration_state();
                        }
                    }
                }
            }
            GameMode::Replay => {
                game.replay_accum += dt;
                while game.replay_index < game.replay_frames.len() {
                    let frame = &game.replay_frames[game.replay_index];
                    if game.replay_accum < frame.dt {
                        break;
                    }
                    game.replay_accum -= frame.dt;
                    game.player = frame.player;
                    game.target_pos = frame.target_pos;
                    game.target_vel = frame.target_vel;
                    if !frame.pulse_echoes.is_empty() {
                        game.last_echoes = frame.pulse_echoes.clone();
                        audio.play_echoes(&frame.pulse_echoes, game.hrtf_profile);
                    }
                    game.replay_index += 1;
                }
                if game.replay_index >= game.replay_frames.len() && !game.replay_frames.is_empty() {
                    game.mode = GameMode::Won;
                }
            }
            GameMode::Won => {
                if is_key_pressed(KeyCode::R) {
                    game = reset_game(
                        game.visual_feedback,
                        game.orientation_hud,
                        game.debug_render,
                        game.direct_only,
                        game.hrtf_profile,
                    );
                    game.recording.clear();
                    game.replay_frames.clear();
                    game.replay_index = 0;
                    game.replay_accum = 0.0;
                }
            }
        }

        if game.debug_render || game.mode == GameMode::Replay {
            draw_debug_render(&game);
        }
        draw_hud(&game);
        if game.orientation_hud {
            draw_orientation_hud(&game);
        }
        if game.visual_feedback {
            draw_visual_feedback(&game);
        }
        next_frame().await;
    }
}
