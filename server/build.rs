//! Nanofile build script: three generation steps.
//!   1. Tailwind CSS: `static/css/input.css` -> `static/css/app.css` (optional only when no
//!      Tailwind binary exists at all; a binary that runs and fails fails the build).
//!   2. esbuild JS: `frontend/entries/*.js` -> `static/js/*.bundle.js` (required, so inline
//!      template scripts keep working).
//!   3. Tray icons (`tray` feature): rasterized from `static/img/favicon.svg`; on Windows the
//!      version resources are embedded via winresource.
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=NANOFILE_BUILD_TS={}", ts);

    // Regenerate the CSS/JS only when an input changes; src/ is included because Tailwind v4
    // scans Rust literals for class names, and a change there would otherwise leave CSS stale.
    println!("cargo:rerun-if-changed=static/css/input.css");
    println!("cargo:rerun-if-changed=templates/");
    println!("cargo:rerun-if-changed=frontend/");
    println!("cargo:rerun-if-changed=src/");
    println!("cargo:rerun-if-changed=static/img/favicon.svg");
    // Tailwind availability itself is an input: when the tool is installed after a
    // build fell back to the placeholder, the next build must regenerate the CSS.
    println!("cargo:rerun-if-changed=node_modules/.bin/tailwindcss");
    println!("cargo:rerun-if-changed=../node_modules/.bin/tailwindcss");
    println!("cargo:rerun-if-changed=package-lock.json");
    println!("cargo:rerun-if-changed=../package-lock.json");

    build_css();
    build_js();
    build_tray_icons();
}

fn build_css() {
    let project_root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let output_path = project_root.join("static/css/app.css");
    let input_path = project_root.join("static/css/input.css");

    let args: [&str; 0] = [];

    if let Some(bin) = which_binary("tailwindcss") {
        run_tailwind(&bin, &args, &input_path, &output_path);
        return;
    }
    if let Some((npx_bin, npx_args)) = which_node_bin("tailwindcss") {
        run_tailwind(npx_bin, &npx_args, &input_path, &output_path);
        return;
    }

    // No Tailwind available at all: fall back to a placeholder so a machine without
    // the tool can still build an unstyled UI (the "optional Tailwind" setup in
    // docs/dev/frontend.md). A binary that *is* found but fails is a build failure
    // below, not a silent unstyled build.
    eprintln!("warning: Tailwind CSS unavailable; UI will be unstyled.");
    let _ = std::fs::write(
        &output_path,
        "/* Tailwind CSS unavailable — UI rendered unstyled. */\n",
    );
}

fn run_tailwind(cmd: &str, extra_args: &[&str], input: &Path, output: &Path) {
    let input_s = input.to_string_lossy().to_string();
    let output_s = output.to_string_lossy().to_string();
    let mut args: Vec<&str> = extra_args.to_vec();
    args.push("-i");
    args.push(&input_s);
    args.push("-o");
    args.push(&output_s);
    args.push("--minify");

    match Command::new(cmd).args(&args).status() {
        Ok(status) if status.success() => {
            println!("cargo:info=✓ Tailwind CSS generated ({})", output.display());
        }
        // Found but broken: a build with a stale placeholder (or a stale app.css)
        // after a failed run is exactly the silent unstyled deployment this script
        // is supposed to prevent. Fail loudly; a missing tool is handled above.
        Ok(status) => panic!(
            "Tailwind CSS ({cmd}) failed with {status}. Fix the tool, or remove it from \
             PATH/node_modules so the documented unstyled fallback applies."
        ),
        Err(error) => panic!(
            "Tailwind CSS ({cmd}) could not be executed: {error}. Fix the tool, or remove it \
             from PATH/node_modules so the documented unstyled fallback applies."
        ),
    }
}

fn build_js() {
    if let Some(bin) = which_binary("esbuild")
        && run_esbuild(&bin)
    {
        return;
    }
    if let Some((npx_bin, npx_args)) = which_node_bin("esbuild")
        && run_esbuild_with(npx_bin, &npx_args)
    {
        return;
    }

    panic!(
        "esbuild is required to bundle the frontend JS but was not found. \
         Install it with `npm install esbuild` or put an `esbuild` binary on PATH."
    );
}

fn run_esbuild(cmd: &str) -> bool {
    run_esbuild_with(cmd, &[])
}

fn run_esbuild_with(cmd: &str, extra_args: &[&str]) -> bool {
    let mut args: Vec<&str> = extra_args.to_vec();
    args.push("frontend/entries/common.js");
    args.push("frontend/entries/file-browser.js");
    args.push("frontend/entries/public-upload.js");
    args.push("frontend/entries/theme-init.js");
    args.push("frontend/entries/public-share.js");
    args.push("frontend/entries/pow.js");
    args.push("--bundle");
    args.push("--minify");
    args.push("--format=iife");
    args.push("--outdir=static/js");
    args.push("--out-extension:.js=.bundle.js");

    match Command::new(cmd).args(&args).status() {
        Ok(s) if s.success() => {
            println!("cargo:info=✓ esbuild bundled frontend JS");
            true
        }
        Ok(s) => {
            println!("cargo:warning=⚠ esbuild failed (exit: {}).", s);
            false
        }
        Err(e) => {
            println!("cargo:warning=⚠ Failed to execute esbuild: {}.", e);
            false
        }
    }
}

/// Try a standalone binary named `name` (project root, then PATH).
fn which_binary(name: &str) -> Option<String> {
    let project_root = std::env::var("CARGO_MANIFEST_DIR").ok()?;
    let project_root_path = Path::new(&project_root);

    let local = project_root_path.join(name);
    if local.exists() {
        return Some(local.to_string_lossy().to_string());
    }

    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            let full = dir.join(name);
            if full.exists() {
                Some(full.to_string_lossy().to_string())
            } else {
                let full_exe = dir.join(format!("{}.exe", name));
                if full_exe.exists() {
                    Some(full_exe.to_string_lossy().to_string())
                } else {
                    None
                }
            }
        })
    })
}

/// Try `node_modules/.bin/{name}` in the crate root, then the workspace root.
fn which_node_bin(name: &str) -> Option<(&'static str, Vec<&'static str>)> {
    let crate_root = std::env::var("CARGO_MANIFEST_DIR").ok()?;

    for base in [
        Path::new(&crate_root).to_path_buf(),
        Path::new(&crate_root).parent()?.to_path_buf(),
    ] {
        let bin = if cfg!(windows) {
            base.join(format!("node_modules/.bin/{}.cmd", name))
        } else {
            base.join(format!("node_modules/.bin/{}", name))
        };
        if bin.exists() {
            return Some((bin.to_string_lossy().to_string().leak(), vec![]));
        }
    }
    None
}

// The repository ships no binary icon assets: the tray and Windows exe assets are rasterized
// from `static/img/favicon.svg` into the two theme variants (straight-alpha 32x32, chosen by
// `src/tray/theme.rs`), a template image for the macOS menu bar (which inverts it itself), and
// `nanofile.ico` (every size the shell asks for, the largest a PNG frame, the favicon rim kept
// so the tile survives a dark shell).
//
// The mark is pure geometry, so rasterizing needs no font and cannot vary with the build
// machine. The tray variants differ only in fills, substituted by `icon_gen::recolor`, so the
// tray cannot drift from the tab.

#[cfg(feature = "tray")]
#[path = "src/tray/icon_gen.rs"]
mod icon_gen;

#[cfg(feature = "tray")]
fn build_tray_icons() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let svg = std::fs::read_to_string(manifest_dir.join("static/img/favicon.svg"))
        .expect("tray feature: failed to read static/img/favicon.svg");

    for (prefix, colors) in [
        ("tray_icon_on_light", icon_gen::MARK_ON_LIGHT),
        ("tray_icon_on_dark", icon_gen::MARK_ON_DARK),
    ] {
        for &size in &icon_gen::TRAY_ICON_SIZES {
            let variant = icon_gen::recolor(&svg, colors);
            let pixmap = rasterize_svg(variant.as_bytes(), size);
            let rgba = straight_alpha(&pixmap);
            let name = format!("{prefix}_{size}.rgba");
            std::fs::write(out_dir.join(&name), &rgba)
                .unwrap_or_else(|e| panic!("tray: failed to write {name}: {e}"));
        }
    }

    // The macOS menu bar inverts a template image itself and caps it at 22 points,
    // so 44px is its Retina representation; Linux asks for the 64px raster from
    // the generated set below.
    let variant = icon_gen::recolor(&svg, icon_gen::MARK_TEMPLATE);
    let pixmap = rasterize_svg(variant.as_bytes(), icon_gen::MACOS_TEMPLATE_SIZE);
    let rgba = straight_alpha(&pixmap);
    std::fs::write(out_dir.join("tray_icon_template.rgba"), &rgba)
        .expect("tray: failed to write tray_icon_template.rgba");

    // The exe icon keeps the plain brand mark: a file icon cannot follow the shell theme. The
    // favicon's rim, painted out elsewhere, outlines the graphite tile on a dark shell.
    // Assembled on every platform so the Linux tray CI job exercises this path, not only a
    // Windows build.
    let mut images = Vec::new();
    for &size in &icon_gen::EXE_ICON_SIZES {
        // Per size: the rim is in device pixels, so its geometry depends on the edge length.
        let exe_mark = icon_gen::exe_mark(&svg, size);
        let pixmap = rasterize_svg(exe_mark.as_bytes(), size);
        let payload = if size == icon_gen::EXE_ICON_PNG_SIZE {
            // Vista+ reads the largest entry as a PNG frame; a DIB would be a 256 KiB unused entry.
            pixmap
                .encode_png()
                .expect("tray: failed to encode the 256px exe icon frame")
        } else {
            icon_gen::dib_from_rgba(size, &straight_alpha(&pixmap))
        };
        images.push((size, payload));
    }
    let ico = icon_gen::build_ico(&images);
    std::fs::write(out_dir.join("nanofile.ico"), ico).expect("tray: failed to write nanofile.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let manifest = manifest_dir.join("nanofile.exe.manifest");
        println!("cargo:rerun-if-changed={}", manifest.display());
        let mut res = winresource::WindowsResource::new();
        res.set_icon(out_dir.join("nanofile.ico").to_str().unwrap());
        res.set_manifest_file(manifest.to_str().expect("the manifest path is valid UTF-8"));
        res.set("FileDescription", "Nanofile server");
        res.set("ProductName", "Nanofile");
        res.set("OriginalFilename", "nanofile.exe");
        let version = std::env::var("CARGO_PKG_VERSION").unwrap();
        res.set("FileVersion", &version);
        res.set("ProductVersion", &version);
        res.compile()
            .expect("tray: failed to embed Windows resources (needs rc.exe or llvm-rc)");
    }
}

#[cfg(not(feature = "tray"))]
fn build_tray_icons() {}

/// Rasterizes an SVG into a `size × size` pixmap, fitting it centered.
///
/// A non-browser rasterizer skips the favicon's `prefers-color-scheme` block, so
/// callers pass a [`icon_gen::recolor`]-ed variant whose literal fills already
/// carry the colours they want.
#[cfg(feature = "tray")]
fn rasterize_svg(svg: &[u8], size: u32) -> tiny_skia::Pixmap {
    let options = usvg::Options::default();
    // usvg 0.51 moved the external-resource hooks out of `Options` into
    // `Resolvers`; the defaults are what the favicon needs (no images, no fonts).
    let resolvers = usvg::Resolvers::default();

    let tree = usvg::Tree::from_data(svg, &options, &resolvers)
        .expect("tray: failed to parse static/img/favicon.svg");
    let svg_size = tree.size();
    let scale = (size as f32 / svg_size.width()).min(size as f32 / svg_size.height());
    let dx = (size as f32 - svg_size.width() * scale) / 2.0;
    let dy = (size as f32 - svg_size.height() * scale) / 2.0;

    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("tray: failed to allocate pixmap");
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy),
        &mut pixmap.as_mut(),
    );
    pixmap
}

/// Straight instead of tiny-skia's premultiplied alpha, as the tray and an ICO DIB expect.
/// (`encode_png` demultiplies on its own, so the PNG frame does not go through here.)
#[cfg(feature = "tray")]
fn straight_alpha(pixmap: &tiny_skia::Pixmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.pixels() {
        let c = px.demultiply();
        out.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    out
}
