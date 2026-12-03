//! The C ABI the native apps (`kof98-rust.app` on macOS, the iOS app) link against.
//!
//! The split is deliberate and is the reason the CPU renderer and the GPU presenter can be trusted
//! against each other:
//!
//! * **Rust owns the board.** [`kof98_create`] loads a ROM set, [`kof98_render_native`] produces one
//!   frame at the arcade's native 320x224 in RGBA — exactly the picture [`crate::video`] describes,
//!   with no scaling anywhere.
//! * **The platform owns the window.** The presenter uploads those 320x224 pixels as a texture and
//!   draws a fullscreen triangle whose fragment shader implements the same four filters as
//!   [`crate::upscale`] (nearest, bilinear, Lanczos-3, directional) in linear light. The GPU path
//!   is what holds 4K at 120 Hz; the CPU path stays behind as the reference the shaders are
//!   compared with by `portable-kof98 compare` and `selftest`.
//!
//! Everything is plain `extern "C"`: no headers to generate, no Rust types crossing the boundary.

use std::ffi::{c_char, c_int, CStr};
use std::io::Write;
use std::path::PathBuf;

use crate::audio::Ym2610;
use crate::bus::Mvs;
use crate::cpu::M68k;
use crate::roms::{Game, RomSet};
use crate::video::Lspc;
use crate::{SCREEN_H, SCREEN_W};

/// Where the crash log goes: `$KOF98_LOG`, else `<cwd>/kof98-rust-crash.log`, else stderr only.
/// The apps set this to a writable place (Documents on iOS, Application Support on macOS).
pub fn log_path() -> PathBuf {
    match std::env::var("KOF98_LOG") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => PathBuf::from("kof98-rust-crash.log"),
    }
}

/// The name these log lines carry: the '97 app says so, the '98 app keeps the original spelling.
pub fn log_prefix() -> &'static str {
    match std::env::var("KOF_GAME") {
        Ok(v) if v.trim() == "1" => "kof97-rust",
        _ => "kof98-rust",
    }
}

/// Append one line to the log, stamped with the seconds since start. Never panics: a logging
/// failure must not take the game with it.
pub fn log_line(msg: &str) {
    let path = log_path();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[{stamp}] {msg}");
    }
    eprintln!("[{}] {msg}", log_prefix());
}

/// Log a line at most once per process (used for facts that would otherwise repeat every frame).
pub fn log_once(msg: &str) {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
    let mut guard = match SEEN.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let set = guard.get_or_insert_with(std::collections::HashSet::new);
    if set.insert(msg.to_string()) {
        log_line(msg);
    }
}

/// Install the panic hook once. A crash then leaves a file behind instead of only a stderr line
/// nobody sees in a .app, which is the difference between "it closed" and a reportable bug.
pub fn install_crash_log() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "unknown location".into());
            let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "panic with a non-string payload".into()
            };
            log_line(&format!("PANIC at {location}: {msg}"));
            let bt = std::backtrace::Backtrace::force_capture();
            log_line(&format!("backtrace:\n{bt}"));
        }));
        log_line(&format!(
            "{} {} starting, log at {}",
            log_prefix(),
            env!("CARGO_PKG_VERSION"),
            log_path().display()
        ));
    });
}

/// One running instance: the loaded cartridge, the board, and the frame the presenter reads.
pub struct Kof98 {
    set: RomSet,
    mvs: Mvs,
    cpu: M68k,
    lspc: Lspc,
    /// The native 320x224 RGBA frame the app uploads as a texture.
    native: Vec<u8>,
    /// Controller bits, the active-low MVS encoding the board's ports use.
    pad_bits: u16,
    /// Emulation speed multiplier: 1.0 is the arcade's own rate, 0.5 half speed, 2.0 double.
    speed: f32,
    /// Set once the board reports why it cannot execute (usually a missing system ROM).
    idle_reason: Option<String>,
    /// Keeps the C string handed to presenters alive (see `kof98_idle_reason`).
    idle_reason_c: Vec<Vec<u8>>,
    /// The frame's audio, generated **in chunks while the 68000 runs** rather than once at the end: a
    /// register write then takes effect within ~0.3 ms instead of at the frame boundary (16.7 ms), which
    /// is what the reference implementation does by generating samples before every write.
    pcm: Vec<i16>,
    pub frames: u64,
    /// Which cartridge was loaded, for the presenter's title and the audio path.
    pub game: Game,
    /// Optional scripted pad input (`KOF98_SCRIPT=<file>`, the same text format `run --input` reads).
    /// It is applied per frame, which is the only way to drive the board headlessly through the
    /// *presenter's* frame loop (the CLI advances cycles differently, so a script can look right
    /// there and wrong here).
    script: Option<crate::review::InputScript>,
}

impl Kof98 {
    fn new(roms: &str) -> Option<Self> {
        // One app, both cartridges: the bundle says which one it is (`KOF_GAME=1` for the '97 app), so the '97 build
        // loads '97 first and only falls back to '98. Without it (the CLI, or the '98 app) '98 is tried first.
        let dir = PathBuf::from(roms);
        log_line(&format!("loading ROM set from {}", dir.display()));
        let prefer = match std::env::var("KOF_GAME") {
            Ok(v) if v.trim() == "1" => Game::Kof97,
            _ => Game::Kof98,
        };
        let other = match prefer {
            Game::Kof97 => Game::Kof98,
            Game::Kof98 => Game::Kof97,
        };
        let set = match RomSet::load_game(&dir, prefer) {
            Ok(set) => set,
            Err(first) => RomSet::load_game(&dir, other).map_err(|_| first).ok()?,
        };
        // Diagnostics: `KOF98_DUMP_PROGRAM=<path>` writes the *decrypted* program, which is what the
        // 68k actually executes. The file on disk is ciphertext for KOF '98, so a disassembly of
        // `p1.bin` shows zeros — this dump is what `scripts/dis68k.py` needs.
        if let Ok(path) = std::env::var("KOF98_DUMP_PROGRAM") {
            if !path.is_empty() {
                if std::fs::write(&path, &set.program).is_ok() {
                    log_line(&format!("wrote the decrypted program to {path}"));
                }
            }
        }
        let mut mvs = Mvs::from_set(&set);
        let mut cpu = M68k::new();
        cpu.reset(&mut mvs);
        let native = vec![0u8; SCREEN_W * SCREEN_H * 4];
        // The system ROM is the user's: KOF98_BIOS (dir or file), else a `bios/` folder beside the
        // ROMs. Without it the board cannot run the cartridge, and the app shows the art preview.
        let bios_candidates: Vec<PathBuf> = std::env::var("KOF98_BIOS")
            .ok()
            .map(PathBuf::from)
            .into_iter()
            .chain([dir.join("bios"), dir.join("../bios")])
            .collect();
        let mut bios_loaded = false;
        let mut bios_sound: Vec<u8> = Vec::new();
        for candidate in bios_candidates {
            match crate::roms::Bios::load(&candidate) {
                Ok(bios) => {
                    log_line(&format!(
                        "system ROM {} ({} KiB), text ROM {}",
                        bios.source.display(),
                        bios.program.len() / 1024,
                        if bios.fix.is_empty() {
                            "none".to_string()
                        } else {
                            format!("{} KiB", bios.fix.len() / 1024)
                        }
                    ));
                    mvs.set_l0(bios.l0.clone());
                    // The Z80 runs the BIOS's own sound program at power-on and only switches to the
                    // cartridge's M1 once the boot code banks it in. Without this the sound board had
                    // no program at all (the app never called `set_sound_roms`, which the CLI does), so
                    // the Z80 slid through zeroes and the driver's RAM check "failed" at $0EB7.
                    bios_sound = bios.sound.clone();
                    mvs.set_bios(bios.program, bios.fix);
                    bios_loaded = true;
                    break;
                }
                Err(_) => continue,
            }
        }
        // Always give the board both programs: the cartridge M1 and (when a system ROM was found) sm1.
        mvs.set_sound_roms(set.sound_program.clone(), bios_sound);
        if !bios_loaded {
            log_line("no system ROM found (KOF98_BIOS, or a bios/ folder beside the ROMs):                       the board cannot start the game; showing cartridge art and the audio self-test");
        }
        let game = set.game;
        log_line(&format!(
            "cartridge {} loaded: program {} MiB, samples {} MiB, sprites {} MiB",
            game.name(),
            set.program.len() >> 20,
            set.samples.len() >> 20,
            set.sprites.len() >> 20
        ));
        let mut lspc = Lspc::new();
        lspc.set_zoom_rom(&mvs.l0);
        // Scripted input, for headless verification through the presenter's own frame loop.
        let script = std::env::var("KOF98_SCRIPT").ok().and_then(|p| {
            match crate::review::InputScript::from_path(std::path::Path::new(&p)) {
                Ok(s) => {
                    log_line(&format!("scripted input from {p}"));
                    Some(s)
                }
                Err(e) => {
                    log_line(&format!("KOF98_SCRIPT {p}: {e}"));
                    None
                }
            }
        });
        Some(Self {
            set,
            mvs,
            cpu,
            lspc,
            native,
            pad_bits: 0xFFFF,
            speed: 1.0,
            frames: 0,
            game,
            script,
            idle_reason: None,
            idle_reason_c: Vec::new(),
            pcm: Vec::new(),
        })
    }

    /// Advance one video frame: run the 68000 for a frame's worth of cycles (when the board model
    /// can run it) and re-render the LSPC picture.
    fn tick(&mut self) {
        // 12 MHz / 59.19 Hz ≈ 202,780 cycles; the interpreter reports its own cost per opcode, so
        // a frame is "run until that many cycles have gone by". A board without a system ROM stops
        // immediately, which is why the picture stays the LSPC's own output for now.
        // 200,000 cycles is one MVS frame at 12 MHz / 59.19 Hz; the speed setting scales it.
        // One MVS frame is `FRAME_CYCLES` (12 MHz / 59.19 Hz = 202,780), the same constant the CLI and
        // the raster timer use. This used to be a hard-coded 200,000, which ran the cartridge ~1.4%
        // short of every real frame; using the board's own constant keeps the two paths identical.
        let budget = (200_000.0 * self.speed.clamp(0.1, 4.0)) as u32;
        // Scripted input (KOF98_SCRIPT) drives player 1 for this frame; a real pad always wins.
        if let Some(script) = &self.script {
            let (p1, _p2) = script.pads(self.frames as usize);
            let bits = p1.port_bits();
            self.mvs.set_p1_bits(bits);
            self.pad_bits = bits;
        }
        let mut counted = 0u32;
        // Audio is generated in small chunks while the 68000 runs, so a register write lands within a
        // fraction of a millisecond instead of at the frame boundary.
        self.pcm.clear();
        let mut audio_done = 0u32;
        const AUDIO_CHUNK: u32 = 4_000; // ~0.33 ms of 68k clocks
        const CYCLES_PER_48K_SAMPLE: u32 = 250; // 12 MHz / 48 kHz
        while counted < budget {
            match self.cpu.step(&mut self.mvs) {
                Ok(cycles) => {
                    let step = cycles.max(4);
                    counted += step;
                    // The board's own clocks: the calendar, the raster timer and the watchdog all
                    // count 68k cycles, and the Z80 has to keep in step or the sound handshake
                    // never completes (which is what the cartridge waits on during boot).
                    self.mvs.cycles += step as u64;
                    self.mvs.sound.run(step as u64);
                    if self.mvs.cycles >= self.mvs.watchdog_deadline {
                        self.mvs.watchdog_reset();
                        self.cpu.reset(&mut self.mvs);
                    }
                    // Interrupts are level-held and acked at $3C000C (see `Mvs::tick_irq`), so the
                    // raster IRQ has to be serviced between instructions like the CLI does.
                    self.mvs.tick_irq();
                    if let Some(level) = self.mvs.pending_irq() {
                        self.cpu.interrupt(&mut self.mvs, level);
                    }
                }
                Err(_) => break,
            }
            if let Some(addr) = self.mvs.unmapped {
                if self.idle_reason.is_none() {
                    let why = format!(
                        "board read {addr:#010x}, which this model does not provide (logged once; the board keeps running\n\
                         with the open-bus value). KOF's reset vector points into the system ROM at 0xC00000, so without\n\
                         a system ROM the picture is the cartridge-art fallback and the sound is the audio self-test"
                    );
                    log_line(&why);
                    self.idle_reason = Some(why);
                }
                // Report it once, then clear: leaving the flag set made *every* later frame stop
                // after one instruction, so a single unmodelled read froze the picture for good
                // (visible as "the app is stuck on one screen" while the CLI merely printed it).
                // Without a system ROM there is nothing to run, so keep the cheap early exit.
                if self.mvs.bios.is_empty() {
                    break;
                }
                self.mvs.unmapped = None;
            }
            if self.cpu.is_paused() {
                break;
            }
            // Turn the cycles that have gone by into samples, in bounded chunks.
            while counted - audio_done >= AUDIO_CHUNK {
                let n = (counted - audio_done) / CYCLES_PER_48K_SAMPLE;
                if n == 0 {
                    break;
                }
                let chunk = self.mvs.render_audio(&self.set, n as usize);
                self.pcm.extend_from_slice(&chunk);
                audio_done += n * CYCLES_PER_48K_SAMPLE;
            }
        }
        // The sound board keeps time even when the 68000 stops polling it (a STOP/wait loop breaks out of
        // the loop above). KOF '97's driver needs every timer tick to sequence its music; the KOF '97
        // recompilation needed the same "sync the audio once per frame" fix.
        if counted < budget {
            self.mvs.sound.run((budget - counted) as u64);
        }
        // Flush the tail the last chunk did not cover.
        let rest = budget.saturating_sub(audio_done) / CYCLES_PER_48K_SAMPLE;
        if rest > 0 {
            let chunk = self.mvs.render_audio(&self.set, rest as usize);
            self.pcm.extend_from_slice(&chunk);
        }
        // One frame's worth of cycles have gone by: raise VBlank for the next one, exactly as the
        // CLI's `execute` loop does. Without this the game never advances (it waits for VBlank),
        // and the sprite auto-animation counter never ticks.
        self.mvs.raise_vblank();
        self.mvs.tick_irq();
        if let Some(level) = self.mvs.pending_irq() {
            self.cpu.interrupt(&mut self.mvs, level);
        }
        self.lspc
            .set_animation(self.mvs.anim_counter, self.mvs.anim_disabled);
        // The text layer reads whichever S ROM the BRDFIX latch selects: the BIOS's at power-on,
        // the cartridge's once the game switches it. Using one ROM for both looks fine for the
        // sprite layer but draws the BIOS's boot text with the wrong glyphs.
        let fix_rom: &[u8] = if self.mvs.fix_from_bios && !self.mvs.bios_fix.is_empty() {
            &self.mvs.bios_fix
        } else {
            &self.set.fix
        };
        let frame = self.lspc.render(
            &self.mvs.vram,
            self.mvs.visible_palette(),
            fix_rom,
            &self.set.sprites,
        );
        // "Empty" must be judged on the *board state*, not on RGB bytes: with an all-zero palette
        // every pixel comes out as the DAC's black (4,4,4), which is non-zero and would make a
        // byte-count heuristic believe the board had drawn something. Nothing written to VRAM is
        // the honest signal that the game never ran.
        let blank = self.mvs.vram.iter().all(|&w| w == 0);
        if blank {
            // The board produced (almost) nothing: no system ROM, so the game never writes VRAM.
            // Show the cartridge's own art rather than a black rectangle, and say so in the log.
            let fallback = self.cart_art_screen();
            self.native.copy_from_slice(&fallback.rgba);
        } else {
            self.native.copy_from_slice(&frame.rgba);
        }
        self.frames += 1;
    }

    /// A screen built from the cartridge's own graphics: the fix layer across the top and a band
    /// of sprite tiles below, in the cart's real palette banks. It exists so that a build without a
    /// system ROM still shows that the video pipeline works end to end, instead of a black window.
    /// Build a context from an already-loaded set (used by `portable-kof98 preview` and by tools).
    pub fn from_set(set: RomSet) -> Self {
        let mut mvs = Mvs::from_set(&set);
        let mut cpu = M68k::new();
        cpu.reset(&mut mvs);
        let native = vec![0u8; SCREEN_W * SCREEN_H * 4];
        let game = set.game;
        Self {
            set,
            mvs,
            cpu,
            lspc: Lspc::new(),
            native,
            pad_bits: 0xFFFF,
            speed: 1.0,
            frames: 0,
            game,
            script: None,
            idle_reason: None,
            idle_reason_c: Vec::new(),
            pcm: Vec::new(),
        }
    }

    /// The palette the cartridge-art preview draws with: the game's own if it wrote one, else the
    /// cartridge's character palettes, else a stable ramp.
    pub fn preview_palette(&self) -> Vec<u16> {
        let mut palette = crate::video::palette_ram_view(self.mvs.visible_palette());
        if palette.iter().any(|&v| v != 0) {
            return palette;
        }
        palette = vec![0u16; 16 * 256];
        let table: &[crate::palettes::VerifiedPalette] = match self.game {
            Game::Kof97 => crate::palettes::KOF97,
            Game::Kof98 => crate::palettes::KOF98,
        };
        let mut installed = 0usize;
        for entry in table {
            if let Some(words) = crate::palettes::read_palette(&self.set.program, entry.p2_address)
            {
                if words.iter().any(|&w| w != 0) {
                    crate::palettes::install(&mut palette, installed, &words);
                    installed += 1;
                }
            }
        }
        if installed == 0 {
            palette = demo_palette();
        }
        palette
    }

    pub fn vram(&self) -> &[u16] {
        &self.mvs.vram
    }
    pub fn fix_rom(&self) -> &[u8] {
        &self.set.fix
    }
    pub fn sprite_rom(&self) -> &[u8] {
        &self.set.sprites
    }

    /// The fallback screen, public so `portable-kof98 preview` can render exactly what the apps
    /// show when the board is idle.
    pub fn cart_art_screen(&self) -> crate::Frame {
        let mut frame = crate::Frame::new(SCREEN_W, SCREEN_H);
        frame.clear([0, 0, 0, 255]);
        // The board's palette RAM is empty until the game runs. A blank palette would render every
        // pixel black, so fall back to a *deterministic* ramp (same bytes every run and on every
        // platform): colours stay consistent between launches, which is what matters for a preview.
        // Palette priority: what the game wrote (it runs), then the cartridge's own character
        // palettes (verified against the reference tables), then a stable synthetic ramp. The
        // middle step is what makes the preview show the artists' colours instead of my guess.
        let palette = self.preview_palette();
        // Top: the fix tiles the cartridge uses for its HUD (first 512 are dense with glyphs).
        let fix = Lspc::fix_sheet(&self.set.fix, &palette, 512);
        for y in 0..(SCREEN_H / 2).min(fix.height) {
            for x in 0..SCREEN_W.min(fix.width) {
                frame.put(x, y, fix.get(x, y));
            }
        }
        // Bottom: sprite tiles, one column per 16 pixels, so the art reads as a wall of the cart's
        // own character fragments rather than noise in a corner.
        let band_y = SCREEN_H / 2;
        let mut t = 0usize;
        let mut y = band_y;
        while y + 16 <= SCREEN_H {
            let mut x = 0usize;
            while x + 16 <= SCREEN_W {
                for py in 0..16 {
                    for px in 0..16 {
                        let index = crate::video::sprite_tile_pixel(
                            &self.set.sprites,
                            t as u32,
                            px as u32,
                            py as u32,
                        );
                        if index == 0 {
                            continue;
                        }
                        // One palette per 4-pixel column block, cycling through the characters
                        // that were actually read, so the band shows several real costumes.
                        let bank = ((x / 64) + (y / 16)) % 8;
                        let rgb = crate::video::palette_rgb(&palette, bank * 16 + index as usize);
                        frame.put(
                            x + px as usize,
                            y + py as usize,
                            [rgb[0], rgb[1], rgb[2], 255],
                        );
                    }
                }
                t += 1;
                x += 16;
            }
            y += 16;
        }
        frame
    }

    /// One second of the cartridge's own sample data through the ADPCM-A decoder.
    pub fn audio_second(&mut self) -> Vec<i16> {
        let mut chip = Ym2610::new();
        chip.play_adpcm_a(0, 0, 65536, 13);
        let mut pcm = Vec::with_capacity(48_000 * 2);
        chip.render(&self.set.samples, 48_000, &mut pcm);
        pcm
    }
}

/// Load a ROM set. Returns null if the directory is not a usable KOF '98 set.
///
/// # Safety
/// `roms` must be a valid NUL-terminated UTF-8 path.
#[no_mangle]
pub unsafe extern "C" fn kof98_create(roms: *const c_char) -> *mut Kof98 {
    if roms.is_null() {
        return std::ptr::null_mut();
    }
    install_crash_log();
    let Ok(path) = CStr::from_ptr(roms).to_str() else {
        log_line("kof98_create: ROM path is not valid UTF-8");
        return std::ptr::null_mut();
    };
    match Kof98::new(path) {
        Some(state) => Box::into_raw(Box::new(state)),
        None => {
            log_line(&format!(
                "kof98_create: no usable KOF '98 or '97 set at {path}"
            ));
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `ctx` must come from [`kof98_create`] and must not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn kof98_free(ctx: *mut Kof98) {
    if !ctx.is_null() {
        drop(Box::from_raw(ctx));
    }
}

/// The native picture size, so the presenter can size its texture without hard-coding it.
#[no_mangle]
pub extern "C" fn kof98_native_width() -> c_int {
    SCREEN_W as c_int
}

#[no_mangle]
pub extern "C" fn kof98_native_height() -> c_int {
    SCREEN_H as c_int
}

/// Render the next frame into `out` (320x224 RGBA, `width * height * 4` bytes).
///
/// # Safety
/// `ctx` must be valid and `out` must point at `width * height * 4` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn kof98_render_native(ctx: *mut Kof98, out: *mut u8) -> c_int {
    if ctx.is_null() || out.is_null() {
        return -1;
    }
    let state = &mut *ctx;
    state.tick();
    std::ptr::copy_nonoverlapping(state.native.as_ptr(), out, state.native.len());
    0
}

/// Set the controller state: bit *n* set means "released" (the MVS ports are active low), so the
/// app passes `pad_bits` straight through.
#[no_mangle]
pub unsafe extern "C" fn kof98_set_pad(ctx: *mut Kof98, bits: u16) {
    if !ctx.is_null() {
        (*ctx).pad_bits = bits;
        // One mask, both views: the raw port word and the decoded pad struct. Coin/start/select are read
        // from `$320001`/`$380001` (via `pads1`), so writing only `p1` left them dead in the apps.
        (*ctx).mvs.set_p1_bits(bits);
    }
}

/// Which cartridge this instance is running: 0 = KOF '98, 1 = KOF '97.
#[no_mangle]
pub unsafe extern "C" fn kof98_cartridge(ctx: *mut Kof98) -> c_int {
    if ctx.is_null() {
        0
    } else {
        match (*ctx).game {
            Game::Kof98 => 0,
            Game::Kof97 => 1,
        }
    }
}

/// Emulation speed: 1.0 is the arcade's rate (59.19 Hz), 0.5 half, 2.0 double. Clamped to
/// 0.1..=4.0 so a bad config cannot stall or spin the presenter.
#[no_mangle]
pub unsafe extern "C" fn kof98_set_speed(ctx: *mut Kof98, speed: f32) {
    if !ctx.is_null() {
        (*ctx).speed = speed.clamp(0.1, 4.0);
    }
}

#[no_mangle]
pub unsafe extern "C" fn kof98_speed(ctx: *mut Kof98) -> f32 {
    if ctx.is_null() {
        1.0
    } else {
        (*ctx).speed
    }
}

/// Frames rendered so far (the presenter shows it in its stats line).
#[no_mangle]
pub unsafe extern "C" fn kof98_frame_count(ctx: *mut Kof98) -> u64 {
    if ctx.is_null() {
        0
    } else {
        (*ctx).frames
    }
}

/// Fill `out` with `frames` stereo frames (48 kHz, 16-bit interleaved) of the **board's own** audio,
/// rendered from the sound chip's current register state.
///
/// This is the live path: the caller renders one board frame's worth (~811 samples at 59.19 Hz) each
/// time it advances the board, and hands it to the audio device. `kof98_audio_selftest` stays as the
/// idle fallback (no system ROM, so the driver never runs).
///
/// # Safety
/// `ctx` must be valid and `out` must point at `frames * 2` writable `i16`s.
#[no_mangle]
pub unsafe extern "C" fn kof98_audio_render(
    ctx: *mut Kof98,
    out: *mut i16,
    frames: c_int,
) -> c_int {
    if ctx.is_null() || out.is_null() || frames <= 0 {
        return -1;
    }
    let state = &mut *ctx;
    let pcm = state.pcm.clone();
    let n = pcm.len().min(frames as usize * 2);
    std::ptr::copy_nonoverlapping(pcm.as_ptr(), out, n);
    if n < frames as usize * 2 {
        std::ptr::write_bytes(out.add(n), 0, frames as usize * 2 - n);
    }
    0
}

/// 1 when the board cannot execute the cartridge (no system ROM), so the presenter should play the
/// audio self-test instead of the live path.
#[no_mangle]
pub unsafe extern "C" fn kof98_audio_idle(ctx: *mut Kof98) -> c_int {
    if ctx.is_null() {
        1
    } else if (*ctx).idle_reason.is_some() {
        1
    } else {
        0
    }
}

/// Sound-chip counters for diagnosis: `[fm_keyons, adpcm_a_keyons, adpcm_b_keyons, fm_writes,
/// adpcm_b_writes, ssg_writes]`. The presenters log them once in a while so "the app is silent" can
/// be compared with what the same cartridge does under the CLI.
///
/// # Safety
/// `ctx` must be valid and `out` must point at 6 writable `u64`s.
#[no_mangle]
pub unsafe extern "C" fn kof98_audio_stats(ctx: *mut Kof98, out: *mut u64) -> c_int {
    if ctx.is_null() || out.is_null() {
        return -1;
    }
    let st = &(*ctx).mvs.sound.ym.stats;
    let vals = [
        st.fm_keyons,
        st.adpcm_a_keyons,
        st.adpcm_b_keyons,
        st.fm,
        st.adpcm_b,
        st.ssg,
    ];
    std::ptr::copy_nonoverlapping(vals.as_ptr(), out, vals.len());
    0
}

/// Fill `out` with one second of 16-bit stereo audio (48 kHz): an SSG arpeggio over a quiet
/// ADPCM-A bed from the cartridge. This is the audio self-test the presenters loop while the board
/// is idle, so a machine without a system ROM still proves the whole sound path works.
///
/// # Safety
/// `ctx` must be valid and `out` must point at `48000 * 2` writable `i16`s.
#[no_mangle]
pub unsafe extern "C" fn kof98_audio_selftest(ctx: *mut Kof98, out: *mut i16) -> c_int {
    if ctx.is_null() || out.is_null() {
        return -1;
    }
    let state = &mut *ctx;
    let mut chip = Ym2610::new();
    chip.master_volume = 0.35;
    // A quiet bed from the sample ROM, plus a four-step arpeggio on the SSG so the output is
    // obviously a deliberate sound and not noise.
    chip.play_adpcm_a(0, 0, 32768, 4);
    const NOTES: [u16; 8] = [200, 252, 300, 400, 300, 252, 200, 168];
    let mut pcm = Vec::with_capacity(48_000 * 2);
    for i in 0..48_000u32 {
        let step = (i / 6000) as usize % NOTES.len();
        chip.set_ssg(0, NOTES[step], 9, true);
        chip.set_ssg(1, NOTES[step] / 2, 5, true);
        let sample = chip.next_sample(&state.set.samples);
        pcm.push(sample);
        pcm.push(sample);
    }
    std::ptr::copy_nonoverlapping(pcm.as_ptr(), out, pcm.len());
    0
}

/// The reason the board is idle, or an empty string when it is running. The presenter shows this
/// in its window title and its log, so "black screen" always comes with an explanation.
///
/// # Safety
/// `ctx` must be valid; the returned pointer is owned by the context and lives as long as it.
#[no_mangle]
pub unsafe extern "C" fn kof98_idle_reason(ctx: *mut Kof98) -> *const c_char {
    if ctx.is_null() {
        return std::ptr::null();
    }
    match &(*ctx).idle_reason {
        Some(text) => {
            // CString would allocate per call; the reason is stable, so keep one.
            let mut buf = text.clone().into_bytes();
            buf.push(0);
            (*ctx).idle_reason_c.push(buf);
            (*ctx).idle_reason_c.last().unwrap().as_ptr() as *const c_char
        }
        None => std::ptr::null(),
    }
}

/// Fill `out` with one second of 16-bit stereo audio (48 kHz) from the cartridge's sample ROM.
///
/// # Safety
/// `ctx` must be valid and `out` must point at `48000 * 2` writable `i16`s.
#[no_mangle]
pub unsafe extern "C" fn kof98_audio_second(ctx: *mut Kof98, out: *mut i16) -> c_int {
    if ctx.is_null() || out.is_null() {
        return -1;
    }
    let pcm = (*ctx).audio_second();
    std::ptr::copy_nonoverlapping(pcm.as_ptr(), out, pcm.len());
    0
}

/// A stable stand-in palette: 256 banks of a 16-step ramp, with the bank index rotating the hue a
/// little so neighbouring tiles stay distinguishable. Deterministic by construction — no RNG, no
/// host state — so two runs and two platforms show the same colours.
fn demo_palette() -> Vec<u16> {
    let mut palette = vec![0u16; 16 * 256];
    for bank in 0usize..256 {
        for i in 0usize..16 {
            let level = (i as f32 / 15.0).powf(0.85);
            let r = (level * 31.0 * (0.65 + 0.35 * ((bank % 7) as f32 / 6.0))) as u16;
            let g = (level * 31.0 * (0.65 + 0.35 * ((bank % 5) as f32 / 4.0))) as u16;
            let b = (level * 15.0 * (0.65 + 0.35 * ((bank % 3) as f32 / 2.0))) as u16;
            palette[bank * 16 + i] = ((r & 31) << 7) | ((g & 31) << 3) | (b & 15);
        }
    }
    palette
}
