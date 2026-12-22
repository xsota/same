use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use same_core::{AppPaths, EventBus, Storage};
use same_ext_api::ExtensionManifest;
use same_ext_wasm::{
    validate_wasm_component, ExtensionPackageManager, InstallSource, WasmExtensionManager,
};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use wit_component::ComponentEncoder;
use zip::write::SimpleFileOptions;

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(subcmd) = args.first().map(String::as_str) else {
        print_usage();
        return Ok(());
    };
    match subcmd {
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        "-V" | "--version" => {
            println!("same-ext {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "init" => cmd_init(&args[1..]),
        "validate" => cmd_validate(&args[1..]),
        "build" => cmd_build(&args[1..]),
        "pack" => cmd_pack(&args[1..]),
        "install" => cmd_install(&args[1..]),
        other => bail!("unknown subcommand {other:?}\n\nRun `same-ext --help` for usage."),
    }
}

fn print_usage() {
    println!(
        "same-ext — SAME Sandboxed Extension CLI

USAGE:
  same-ext init <dir> [--id <ext-id>] [--name <title>] [--sdk-path <path>]
  same-ext validate <dir-or-archive>
  same-ext build [<dir>] [--release]
  same-ext pack [<dir>] [-o <output.tar.gz|.zip>]
  same-ext install <source> [--data-dir <dir>] [--enable]
"
    );
}

fn cmd_init(args: &[String]) -> Result<()> {
    let mut dir: Option<PathBuf> = None;
    let mut ext_id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut sdk_path: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--id" => {
                i += 1;
                ext_id = Some(args.get(i).context("--id requires a value")?.clone());
            }
            "--name" => {
                i += 1;
                name = Some(args.get(i).context("--name requires a value")?.clone());
            }
            "--sdk-path" => {
                i += 1;
                sdk_path = Some(args.get(i).context("--sdk-path requires a value")?.clone());
            }
            flag if flag.starts_with('-') => bail!("unknown option {flag}"),
            pos => {
                if dir.is_some() {
                    bail!("unexpected argument {pos}");
                }
                dir = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }

    let dir = dir.context("usage: same-ext init <dir> [--id <ext-id>] [--name <title>]")?;
    let folder_slug = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("my-extension")
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    let ext_id = ext_id.unwrap_or_else(|| format!("community.{folder_slug}"));
    let title = name.unwrap_or_else(|| folder_slug.clone());

    let sdk_dep = match sdk_path {
        Some(p) => format!("same-ext-sdk = {{ path = {:?} }}", p),
        None => "same-ext-sdk = \"1.0\"".to_string(),
    };

    fs::create_dir_all(dir.join("src"))?;
    fs::create_dir_all(dir.join("assets"))?;

    let cargo_toml = format!(
        r#"[package]
name = "{folder_slug}"
version = "0.1.0"
edition = "2021"
license = "MIT"

[lib]
crate-type = ["cdylib"]

[dependencies]
{sdk_dep}
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
"#
    );
    fs::write(dir.join("Cargo.toml"), cargo_toml)?;

    let extension_toml = format!(
        r#"id = "{ext_id}"
version = "0.1.0"
kind = "wasm"
official = false
license = "MIT"

[name]
ja = "{title}"
en = "{title}"

[description]
ja = "{title} サンプル Extension"
en = "{title} sandboxed SAME extension"

[author]
name = "Community Developer"

[compatibility]
same_version = ">=0.20.0"
extension_api = "^1.0.0"

[runtime]
entrypoint = "extension.wasm"
memory_limit_mb = 32
timeout_ms = 500
fuel_limit = 5000000
storage_quota_kb = 4096

[capabilities]
ui = true
storage = true
events = []
mcp_tools = false
session_metadata = false
notifications = false
settings = false

[[contributions.views]]
id = "main"

[contributions.views.label]
ja = "{title}"
en = "{title}"

[[contributions.commands]]
id = "open"
hint = "Open {title}"

[contributions.commands.label]
ja = "{title} を開く"
en = "Open {title}"
"#
    );
    ExtensionManifest::from_toml_str(&extension_toml)
        .with_context(|| format!("invalid generated id or manifest for {ext_id}"))?;
    fs::write(dir.join("extension.toml"), extension_toml)?;

    let lib_rs = format!(
        r#"use same_ext_sdk::{{
    export_extension, navigation, storage, DeclarativeUiTree, ExtensionGuest, UiActionResponse,
    UiButtonVariant, UiNode, UiTextSize, UiTone,
}};

struct StarterExtension;

impl ExtensionGuest for StarterExtension {{
    fn render_surface(
        _surface_kind: &str,
        _surface_id: &str,
        _context_json: &str,
    ) -> Result<DeclarativeUiTree, String> {{
        let count: u64 = storage::get_json("clicks")?.unwrap_or(0);
        Ok(DeclarativeUiTree::new(UiNode::VStack {{
            gap: 12,
            padding: 0,
            children: vec![
                UiNode::Text {{
                    text: "{title}".to_string(),
                    size: UiTextSize::Lg,
                    tone: UiTone::Default,
                    bold: true,
                }},
                UiNode::Text {{
                    text: format!("Button clicked {{count}} time(s)"),
                    size: UiTextSize::Sm,
                    tone: UiTone::Muted,
                    bold: false,
                }},
                UiNode::Button {{
                    id: "inc".to_string(),
                    label: "Increment".to_string(),
                    variant: UiButtonVariant::Primary,
                    action_id: "increment".to_string(),
                    disabled: false,
                }},
            ],
        }}))
    }}

    fn on_ui_action(
        surface_kind: &str,
        surface_id: &str,
        action_id: &str,
        _payload_json: &str,
    ) -> Result<UiActionResponse, String> {{
        if action_id == "increment" {{
            let next: u64 = storage::get_json::<u64>("clicks")?.unwrap_or(0) + 1;
            storage::set_json("clicks", &next)?;
        }}
        let tree = Self::render_surface(surface_kind, surface_id, "{{}}")?;
        Ok(UiActionResponse {{
            tree: Some(tree),
            notify: None,
            open_view: None,
            ..UiActionResponse::default()
        }})
    }}

    fn on_command(_command_id: &str) -> Result<(), String> {{
        navigation::open_view("main")
    }}
}}

export_extension!(StarterExtension);
"#
    );
    fs::write(dir.join("src/lib.rs"), lib_rs)?;
    fs::write(
        dir.join("README.md"),
        format!("# {title}\n\nID: `{ext_id}`\n\nBuild with `same-ext build . --release`.\n"),
    )?;
    fs::write(dir.join("LICENSE"), "MIT License\n")?;

    println!("Initialized SAME extension `{ext_id}` in {}", dir.display());
    Ok(())
}

fn validate_dir(dir: &Path) -> Result<(ExtensionManifest, PathBuf, Vec<u8>)> {
    let manifest_path = dir.join("extension.toml");
    let toml_str = fs::read_to_string(&manifest_path)
        .with_context(|| format!("missing {}", manifest_path.display()))?;
    let manifest = ExtensionManifest::from_toml_str(&toml_str)
        .with_context(|| format!("invalid manifest {}", manifest_path.display()))?;
    if manifest.official {
        bail!("third-party package manifest must set official = false");
    }
    let wasm_rel = Path::new(&manifest.runtime.entrypoint);
    if wasm_rel.is_absolute()
        || wasm_rel
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        bail!(
            "invalid runtime.entrypoint {:?}",
            manifest.runtime.entrypoint
        );
    }
    let wasm_path = dir.join(wasm_rel);
    let wasm_bytes = fs::read(&wasm_path)
        .with_context(|| format!("missing WASM artifact {}", wasm_path.display()))?;
    let engine = same_ext_wasm::host::make_wasm_engine()?;
    validate_wasm_component(&engine, &wasm_bytes)
        .with_context(|| format!("component validation failed for {}", wasm_path.display()))?;
    Ok((manifest, wasm_path, wasm_bytes))
}

fn cmd_validate(args: &[String]) -> Result<()> {
    let target = args
        .first()
        .context("usage: same-ext validate <dir-or-archive>")?;
    let path = PathBuf::from(target);
    if path.is_dir() {
        let (manifest, wasm_path, wasm_bytes) = validate_dir(&path)?;
        println!(
            "VALID: {} v{} ({} bytes, component validated at {})",
            manifest.id,
            manifest.version,
            wasm_bytes.len(),
            wasm_path.display()
        );
        return Ok(());
    }
    if path.is_file() {
        let tmp = env::temp_dir().join(format!("same-ext-validate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp)?;
        let res = (|| {
            extract_archive(&path, &tmp)?;
            let root = resolve_manifest_root(&tmp)?;
            let (manifest, _, wasm_bytes) = validate_dir(&root)?;
            println!(
                "VALID ARCHIVE: {} v{} ({} bytes component)",
                manifest.id,
                manifest.version,
                wasm_bytes.len()
            );
            Ok(())
        })();
        let _ = fs::remove_dir_all(&tmp);
        return res;
    }
    bail!("path not found: {}", path.display());
}

fn cmd_build(args: &[String]) -> Result<()> {
    let mut dir: Option<PathBuf> = None;
    let mut release = false;
    for arg in args {
        match arg.as_str() {
            "--release" => release = true,
            flag if flag.starts_with('-') => bail!("unknown flag {flag}"),
            pos => {
                if dir.is_some() {
                    bail!("unexpected positional argument {pos}");
                }
                dir = Some(PathBuf::from(pos));
            }
        }
    }
    let dir = dir.unwrap_or_else(|| PathBuf::from("."));
    let dir = fs::canonicalize(&dir).unwrap_or(dir);
    let manifest_path = dir.join("extension.toml");
    let toml_str = fs::read_to_string(&manifest_path)
        .with_context(|| format!("missing {}", manifest_path.display()))?;
    let manifest = ExtensionManifest::from_toml_str(&toml_str)?;

    let cargo_toml_str = fs::read_to_string(dir.join("Cargo.toml"))
        .with_context(|| format!("missing Cargo.toml in {}", dir.display()))?;
    let cargo_toml: toml::Value = toml::from_str(&cargo_toml_str)?;
    let crate_name = cargo_toml
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|v| v.as_str())
        .context("missing [package].name in Cargo.toml")?
        .replace('-', "_");

    let mut cmd = Command::new("cargo");
    cmd.current_dir(&dir)
        .arg("build")
        .arg("--target")
        .arg("wasm32-unknown-unknown");
    if release {
        cmd.arg("--release");
    }
    let status = cmd
        .status()
        .context("failed to execute cargo build --target wasm32-unknown-unknown")?;
    if !status.success() {
        bail!("cargo build --target wasm32-unknown-unknown failed with status {status}");
    }

    let profile = if release { "release" } else { "debug" };
    let target_dir = find_target_dir(&dir)?;
    let core_wasm_path = target_dir
        .join("wasm32-unknown-unknown")
        .join(profile)
        .join(format!("{crate_name}.wasm"));
    let core_bytes = fs::read(&core_wasm_path).with_context(|| {
        format!(
            "compiled module not found at {} (ensure [lib] crate-type = [\"cdylib\"])",
            core_wasm_path.display()
        )
    })?;

    let component_bytes = ComponentEncoder::default()
        .module(&core_bytes)
        .context("failed to load core WASM module into ComponentEncoder")?
        .validate(true)
        .encode()
        .context("failed to encode WASM Component Model binary")?;

    let engine = same_ext_wasm::host::make_wasm_engine()?;
    validate_wasm_component(&engine, &component_bytes)
        .context("built WASM component failed SAME host validation")?;

    let out_path = dir.join(&manifest.runtime.entrypoint);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&out_path, &component_bytes)?;
    println!(
        "Built component {} ({} bytes) for {} v{}",
        out_path.display(),
        component_bytes.len(),
        manifest.id,
        manifest.version
    );
    Ok(())
}

fn find_target_dir(manifest_dir: &Path) -> Result<PathBuf> {
    if let Ok(output) = Command::new("cargo")
        .current_dir(manifest_dir)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
    {
        if output.status.success() {
            if let Ok(meta) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                if let Some(dir) = meta.get("target_directory").and_then(|v| v.as_str()) {
                    return Ok(PathBuf::from(dir));
                }
            }
        }
    }
    Ok(manifest_dir.join("target"))
}

fn cmd_pack(args: &[String]) -> Result<()> {
    let mut dir: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" | "--output" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).context("-o requires a path")?));
            }
            flag if flag.starts_with('-') => bail!("unknown flag {flag}"),
            pos => {
                if dir.is_some() {
                    bail!("unexpected argument {pos}");
                }
                dir = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }
    let dir = dir.unwrap_or_else(|| PathBuf::from("."));
    let (manifest, _, _) = validate_dir(&dir)?;

    let out_path =
        out.unwrap_or_else(|| dir.join(format!("{}-{}.tar.gz", manifest.id, manifest.version)));
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let files = collect_package_files(&dir, &manifest)?;
    let out_name = out_path.to_string_lossy().to_lowercase();
    if out_name.ends_with(".zip") {
        let file = File::create(&out_path)?;
        let mut zw = zip::ZipWriter::new(file);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (rel, full) in &files {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            zw.start_file(rel_str, opts)?;
            let data = fs::read(full)?;
            zw.write_all(&data)?;
        }
        zw.finish()?;
    } else if out_name.ends_with(".tar.gz") || out_name.ends_with(".tgz") {
        let file = File::create(&out_path)?;
        let enc = GzEncoder::new(file, Compression::default());
        let mut tar = tar::Builder::new(enc);
        for (rel, full) in &files {
            tar.append_path_with_name(full, rel)?;
        }
        let enc = tar.into_inner()?;
        enc.finish()?;
    } else {
        bail!("unsupported output format (expected .tar.gz, .tgz, or .zip)");
    }

    let archive_bytes = fs::read(&out_path)?;
    let digest = Sha256::digest(&archive_bytes);
    let sha_hex = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let sha_path = PathBuf::from(format!("{}.sha256", out_path.display()));
    fs::write(
        &sha_path,
        format!(
            "{sha_hex}  {}\n",
            out_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("extension")
        ),
    )?;
    println!(
        "Packed {} ({} bytes, sha256: {})",
        out_path.display(),
        archive_bytes.len(),
        sha_hex
    );
    Ok(())
}

fn collect_package_files(
    dir: &Path,
    manifest: &ExtensionManifest,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut list = vec![
        (PathBuf::from("extension.toml"), dir.join("extension.toml")),
        (
            PathBuf::from(&manifest.runtime.entrypoint),
            dir.join(&manifest.runtime.entrypoint),
        ),
    ];
    for opt in ["README.md", "LICENSE"] {
        let p = dir.join(opt);
        if p.is_file() {
            list.push((PathBuf::from(opt), p));
        }
    }
    let assets_dir = dir.join("assets");
    if assets_dir.is_dir() {
        collect_recursive(&assets_dir, Path::new("assets"), &mut list)?;
    }
    Ok(list)
}

fn collect_recursive(
    src_dir: &Path,
    rel_prefix: &Path,
    out: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<()> {
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let full = entry.path();
        let rel = rel_prefix.join(name);
        if full.is_dir() {
            collect_recursive(&full, &rel, out)?;
        } else if full.is_file() {
            out.push((rel, full));
        }
    }
    Ok(())
}

fn cmd_install(args: &[String]) -> Result<()> {
    let mut source_raw: Option<String> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut enable = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(
                    args.get(i)
                        .context("--data-dir requires a directory path")?,
                ));
            }
            "--enable" => enable = true,
            flag if flag.starts_with('-') => bail!("unknown flag {flag}"),
            pos => {
                if source_raw.is_some() {
                    bail!("unexpected argument {pos}");
                }
                source_raw = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let source_raw =
        source_raw.context("usage: same-ext install <source> [--data-dir <dir>] [--enable]")?;
    let source = InstallSource::from_input(&source_raw)?;

    let root = match data_dir {
        Some(d) => d,
        None => AppPaths::resolve()?.data_dir,
    };
    fs::create_dir_all(&root)?;
    let storage = Arc::new(Storage::open(&root.join("same.db"))?);
    let events = EventBus::new(64);
    let manager = WasmExtensionManager::new(Arc::clone(&storage), events)?;
    let pkg = ExtensionPackageManager::new(Arc::clone(&storage), root.join("extensions"), manager);

    let res = if enable {
        let r = pkg.install_and_grant_all(source)?;
        storage.set_extension_enabled(&r.record.id, true)?;
        r
    } else {
        pkg.install(source)?
    };
    println!(
        "Installed {} v{} (sha256: {}, capabilities: {}, enabled: {})",
        res.record.id, res.manifest.version, res.record.sha256, res.requested_capabilities, enable
    );
    Ok(())
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    let name = archive.to_string_lossy().to_lowercase();
    let file = File::open(archive)?;
    if name.ends_with(".zip") {
        let mut zr = zip::ZipArchive::new(file)?;
        for i in 0..zr.len() {
            let mut entry = zr.by_index(i)?;
            let Some(enclosed) = entry.enclosed_name() else {
                bail!("unsafe zip entry");
            };
            let target = dest.join(&enclosed);
            if entry.is_dir() {
                fs::create_dir_all(&target)?;
            } else {
                if let Some(p) = target.parent() {
                    fs::create_dir_all(p)?;
                }
                let mut out = File::create(&target)?;
                std::io::copy(&mut entry, &mut out)?;
            }
        }
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let dec = GzDecoder::new(file);
        let mut tar = tar::Archive::new(dec);
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            if path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
                bail!("unsafe tar entry {:?}", path);
            }
            let target = dest.join(&path);
            if entry.header().entry_type().is_dir() {
                fs::create_dir_all(&target)?;
            } else if entry.header().entry_type().is_file() {
                if let Some(p) = target.parent() {
                    fs::create_dir_all(p)?;
                }
                let mut out = File::create(&target)?;
                std::io::copy(&mut entry, &mut out)?;
            }
        }
    } else {
        return Err(anyhow!("unsupported archive format: {}", archive.display()));
    }
    Ok(())
}

fn resolve_manifest_root(dir: &Path) -> Result<PathBuf> {
    if dir.join("extension.toml").is_file() {
        return Ok(dir.to_path_buf());
    }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.path().is_dir() {
            subdirs.push(entry.path());
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("extension.toml").is_file() {
        return Ok(subdirs.remove(0));
    }
    bail!("extension.toml not found inside archive");
}
