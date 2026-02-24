# Echo Game

A Rust + `macroquad` + `rodio` prototype for a sound-first echolocation game.

You move inside a dark box and use sonar-like pulses to locate and capture a moving target. The project includes optional visual/debug overlays, replay mode, and an in-game HRTF calibration flow for tuning directional audio cues.

## Features

- Real-time synthesized echo pulses (stereo binaural-style cues)
- Moving target in a bounded 3D room
- Optional visual feedback and debug room rendering
- Orientation HUD and aim reticle overlays
- Replay mode after capture
- In-game HRTF calibration with saved profile values

## Requirements

- Rust toolchain (stable)
- Audio output device
- Headphones recommended (the game is designed around stereo directional cues)

## Run

```bash
cargo run --release
```

## Controls

- `W` / `S`: move forward/back
- Mouse: aim
- Arrow keys: trim aim (yaw/pitch)
- `Space`: emit pulse
- `V`: toggle visual feedback panel
- `H`: toggle orientation HUD
- `G`: toggle debug render
- `T`: toggle direct-only echoes
- `J`: toggle guidance-only cues
- `F`: freeze target
- `C`: enter/exit calibration mode
- `Esc`: quit (saves HRTF profile)

### Calibration Mode

- `P`: play/replay calibration cue
- `1` / `2`: answer direction prompt
- `3`: can't tell
- `Enter`: advance to next calibration stage
- `C`: exit calibration mode

### After Capturing the Target

- `Y`: replay
- `R`: spawn a new target
- `B`: return from replay to win screen

## Screenshots

### Gameplay (Debug Off)

![Gameplay debug off](screenshot_debug_off.png)

### Gameplay (Debug On)

![Gameplay debug on](screenshot_debug_on.png)

### Debug + Visual Feedback

![Debug and visual feedback](screenshot_debug_visual_on.png)

## Notes

- `echo_game_hrtf_profile.txt` stores calibration/profile values and is updated by the game at runtime.
- The current project is a prototype and does not yet include automated tests.
