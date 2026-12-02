//! Writes `core-options.csv`: every option each shipped core declares, for every system it plays,
//! with the environment variable that sets it, SovEmu's own default and what SovEmu knows of its
//! cost. The documentation links to it instead of listing hundreds of options on a page.
//!
//! ```text
//! sovemu-worker probe <cores dir> > probe.json        # what each core declares
//! cargo run -p sovemu-library --example core_options_csv -- probe.json > SovEmu.Library/core-options.csv
//! ```
//!
//! `scripts/core-options.sh` does both. Rerun it when the cores move to a new libretro release, or
//! when a system's options, its GPU options or the notes below change; a test in `systems.rs`
//! fails while the file and the systems table disagree.
//!
//! FinalBurn Neo declares its options only once a game is loaded, so its systems have no rows.

use std::collections::BTreeMap;
use std::error::Error;
use std::io::Write as _;

use serde::Deserialize;
use sovemu_library::systems::SYSTEMS;

#[derive(Debug, Deserialize)]
struct Probed {
    path: String,
    name: Option<String>,
    version: Option<String>,
    #[serde(default)]
    variables: Vec<Variable>,
}

#[derive(Debug, Deserialize)]
struct Variable {
    key: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    info: String,
    category: Option<String>,
    #[serde(default)]
    choices: Vec<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    default: String,
}

/// The picture's size is what a stream pays for: every pixel is encoded, sent and decoded.
const RESOLUTION: &str = "Raises the picture's size. Every pixel is encoded on the server, sent \
    and decoded by the player's device: at 2x a Fire TV could not decode 60 fps \
    (sovereign-media/SovEmu#296). Keep the console's own resolution unless every device that \
    plays the system keeps up.";
const SERVER_FILTER: &str = "Filters the picture on the server, which widens or blurs it for \
    the encoder. SovEmu's clients draw display filters on the player's own GPU instead.";
const VULKAN_ONLY: &str = "Works only with the core's Vulkan renderer, which SovEmu does not \
    offer (OpenGL only): no effect.";
const WIDESCREEN: &str = "Changes the picture's shape, and breaks some games.";
const SPRITES: &str = "Draws more sprites on a line than the console could, so busy scenes \
    flicker less. The few games that hid a sprite behind the limit show it. Costs next to \
    nothing.";

/// What SovEmu knows of an option beyond the core's own words: its cost on a streaming server,
/// and why SovEmu sets it. Keyed by core and option; every key must be one the core declares.
const NOTES: &[(&str, &str, &str)] = &[
    // PlayStation: Beetle PSX HW.
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_renderer",
        "SovEmu draws in software, and with OpenGL \
        (hardware_gl) on a hardware GPU. OpenGL on Mesa's software renderer would be slower \
        than Beetle's own. hardware_vk does nothing (no Vulkan).",
    ),
    ("mednafen_psx_hw", "beetle_psx_hw_internal_resolution", RESOLUTION),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_pgxp_mode",
        "SovEmu uses memory only on a hardware GPU: \
        less wobble, few problems. Memory + CPU costs much more CPU and breaks geometry in some \
        games.",
    ),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_pgxp_texture",
        "SovEmu turns it on with PGXP on a \
        hardware GPU: textures no longer warp.",
    ),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_depth",
        "SovEmu draws 32-bit colour on a hardware GPU, \
        with dithering off: smooth gradients instead of the console's grain, which a stream \
        spends its bits on (docs/research/psx-dithering-2026-12.md).",
    ),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_dither_mode",
        "SovEmu turns dithering off on a hardware \
        GPU, with 32-bit colour. On a dithered test scene VP9 took all of 5,000 kbps and still \
        drew 14% of pixels visibly wrong; smooth, it needed 1,180 kbps for 1%, and decoded in \
        under half the time. Off without 32-bit colour shows colour bands.",
    ),
    ("mednafen_psx_hw", "beetle_psx_hw_pgxp_nclip", "The core warns that some games lock up."),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_pgxp_vertex",
        "The core recommends leaving it off: \
        glitches.",
    ),
    ("mednafen_psx_hw", "beetle_psx_hw_msaa", VULKAN_ONLY),
    ("mednafen_psx_hw", "beetle_psx_hw_adaptive_smoothing", VULKAN_ONLY),
    ("mednafen_psx_hw", "beetle_psx_hw_mdec_yuv", VULKAN_ONLY),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_cd_access_method",
        "SovEmu reads discs on a thread of \
        their own (async), so a library on a slow share does not stall the game. Pre-cache \
        holds the whole disc in memory, past a session's 1 GiB limit.",
    ),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_cd_fastload",
        "Shorter loading, but the core warns of \
        timing errors; some games break.",
    ),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_skip_bios",
        "The core warns of compatibility problems, \
        with copy-protected PAL games among others.",
    ),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_cpu_freq_scale",
        "Can remove slowdown in some games, for \
        more CPU; some effects run too fast.",
    ),
    (
        "mednafen_psx_hw",
        "beetle_psx_hw_gte_overclock",
        "Can smooth frame rates in 3D games; some \
        effects run too fast.",
    ),
    ("mednafen_psx_hw", "beetle_psx_hw_widescreen_hack", WIDESCREEN),
    // Nintendo 64: Mupen64Plus-Next.
    (
        "mupen64plus_next",
        "mupen64plus-43screensize",
        "SovEmu streams 640x480, twice the N64's \
        own resolution. Larger sizes cost as any higher resolution does: see \
        mupen64plus-EnableNativeResFactor.",
    ),
    ("mupen64plus_next", "mupen64plus-EnableNativeResFactor", RESOLUTION),
    (
        "mupen64plus_next",
        "mupen64plus-rdp-plugin",
        "GLideN64 is the one that works: parallel \
        needs Vulkan, which SovEmu does not offer, and angrylion draws on the CPU, far too \
        slowly to stream.",
    ),
    (
        "mupen64plus_next",
        "mupen64plus-MultiSampling",
        "Costs GPU time; very slow on Mesa's \
        software renderer.",
    ),
    ("mupen64plus_next", "mupen64plus-aspect", WIDESCREEN),
    // Dreamcast: Flycast.
    ("flycast", "reicast_internal_resolution", RESOLUTION),
    (
        "flycast",
        "reicast_threaded_rendering",
        "SovEmu turns it off, and it must stay off: \
        SovEmu's OpenGL context is current only on the thread that runs the core.",
    ),
    (
        "flycast",
        "reicast_detect_vsync_swap_interval",
        "SovEmu turns it on: without threaded rendering a game drawing at 30 or 20 fps otherwise \
        plays at two or three times its speed. A game whose frame rate never settles still \
        runs fast.",
    ),
    (
        "flycast",
        "reicast_alpha_sorting",
        "Per-pixel is the most accurate transparency, and \
        heavier on the GPU.",
    ),
    ("flycast", "reicast_texupscale", "Upscales textures on the CPU: costly."),
    ("flycast", "reicast_widescreen_hack", WIDESCREEN),
    // GameCube: Dolphin.
    ("dolphin", "dolphin_efb_scale", RESOLUTION),
    (
        "dolphin",
        "dolphin_max_anisotropy",
        "SovEmu uses 4x (2) on a hardware GPU: sharper \
        textures without a pixel more to stream.",
    ),
    (
        "dolphin",
        "dolphin_shader_compilation_mode",
        "SovEmu compiles shaders in the background on \
        a hardware GPU (2), so a new effect does not drop a frame. Ubershaders are too heavy \
        for Mesa's software renderer.",
    ),
    ("dolphin", "dolphin_widescreen_hack", WIDESCREEN),
    // PlayStation 2: LRPS2.
    ("pcsx2", "pcsx2_upscale_multiplier", RESOLUTION),
    (
        "pcsx2",
        "pcsx2_renderer",
        "OpenGL is what SovEmu offers: Vulkan and paraLLEl-GS need \
        Vulkan, and Software is too slow to stream.",
    ),
    (
        "pcsx2",
        "pcsx2_shared_memory_cards",
        "SovEmu keeps memory cards per game, in the player's \
        saves.",
    ),
    ("pcsx2", "pcsx2_widescreen_hint", WIDESCREEN),
    // Vectrex.
    (
        "vecx",
        "vecx_use_hw",
        "SovEmu draws in software, at 330x410. Hardware draws 824x1024 with \
        OpenGL whenever workers may render with a GPU: six times the pixels to stream, and \
        about 15 times slower to emulate on Mesa's software renderer.",
    ),
    ("vecx", "vecx_res_hw", RESOLUTION),
    ("vecx", "vecx_res_multi", RESOLUTION),
    // Sprite limits.
    ("fceumm", "fceumm_nospritelimit", SPRITES),
    ("genesis_plus_gx", "genesis_plus_gx_no_sprite_limit", SPRITES),
    ("mednafen_pce_fast", "pce_fast_nospritelimit", SPRITES),
    ("gearcoleco", "gearcoleco_no_sprite_limit", SPRITES),
    ("picodrive", "picodrive_sprlim", SPRITES),
    (
        "snes9x",
        "snes9x_reduce_sprite_flicker",
        "Draws more sprites on a line, so busy scenes \
        flicker less. The core calls it unsafe: a game that hid a sprite behind the limit shows \
        it. No cost measured (Castle Platformer: about 1,700 fps either way).",
    ),
    // Filters drawn on the server.
    ("fceumm", "fceumm_ntsc_filter", SERVER_FILTER),
    ("snes9x", "snes9x_blargg", SERVER_FILTER),
    ("genesis_plus_gx", "genesis_plus_gx_blargg_ntsc_filter", SERVER_FILTER),
    ("stella", "stella_filter", SERVER_FILTER),
    // Sound and colour.
    ("fceumm", "fceumm_sndquality", "SovEmu resamples at high quality, for very little CPU."),
    (
        "genesis_plus_gx",
        "genesis_plus_gx_ym2612",
        "The Nuked choices are exact, and the core \
        warns of substantial CPU requirements.",
    ),
    ("handy", "handy_gfx_colors", "The core warns that 24-bit costs noticeably more."),
    ("mednafen_wswan", "wswan_gfx_colors", "The core warns that 24-bit is slower."),
    (
        "mgba",
        "mgba_interframe_blending",
        "SovEmu blends only the pixels that change every other \
        frame (mix_smart): sprites that flicker for transparency look as they did on the LCD, \
        and motion does not smear.",
    ),
];

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args().nth(1).ok_or("usage: core_options_csv <probe.json>")?;
    let probed: Vec<Probed> = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    let cores: BTreeMap<String, &Probed> = probed
        .iter()
        .filter_map(|p| {
            let file = std::path::Path::new(&p.path).file_name()?.to_str()?;
            Some((file.split("_libretro.").next()?.to_owned(), p))
        })
        .collect();

    for (core, key, _) in NOTES {
        let declared = cores.get(*core).is_some_and(|c| c.variables.iter().any(|v| v.key == *key));
        if !declared {
            return Err(format!("a note for {core} {key}, which the core does not declare").into());
        }
    }

    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "system,system_name,core,core_name,core_version,core_choice,option,environment_variable,\
         category,description,info,values,value_labels,core_default,sovemu_default,\
         sovemu_default_on_gpu,notes"
    )?;
    for system in SYSTEMS {
        for (i, core) in system.cores.iter().enumerate() {
            let Some(probed) = cores.get(*core) else {
                return Err(format!("{core} ({}) is not in {path}", system.id).into());
            };
            for v in &probed.variables {
                let ours = |list: &[(&str, &'static str)]| {
                    list.iter().find(|(k, _)| *k == v.key).map_or("", |(_, value)| *value)
                };
                let note = NOTES
                    .iter()
                    .find(|(c, k, _)| c == core && *k == v.key)
                    .map_or(String::new(), |(_, _, n)| {
                        n.split_whitespace().collect::<Vec<_>>().join(" ")
                    });
                // Labels only where one differs from its value, as `value: label`.
                let labels: Vec<String> = v
                    .choices
                    .iter()
                    .zip(&v.labels)
                    .filter(|(c, l)| c != l && !l.is_empty())
                    .map(|(c, l)| format!("{c}: {l}"))
                    .collect();
                let row = [
                    system.id.to_owned(),
                    system.name.to_owned(),
                    (*core).to_owned(),
                    probed.name.clone().unwrap_or_default(),
                    probed.version.clone().unwrap_or_default(),
                    if i == 0 { "default" } else { "alternative" }.to_owned(),
                    v.key.clone(),
                    format!("SovEmu__Systems__{}__Options__{}", system.id, v.key),
                    v.category.clone().unwrap_or_default(),
                    v.description.clone(),
                    v.info.clone(),
                    v.choices.join("|"),
                    labels.join("|"),
                    v.default.clone(),
                    ours(system.options).to_owned(),
                    ours(system.gpu_options).to_owned(),
                    note,
                ];
                let row: Vec<String> = row.iter().map(|f| field(f)).collect();
                writeln!(out, "{}", row.join(","))?;
            }
        }
    }
    Ok(())
}

/// One CSV field (RFC 4180): quoted when it holds a comma, a quote or a line break.
fn field(s: &str) -> String {
    let s = s.replace(['\r', '\n'], " ");
    if s.contains([',', '"']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}
