//! 构建脚本（M5 发布工程）：为 Windows 可执行文件嵌入图标、版本信息资源与 asInvoker manifest。
//!
//! - 调用 Windows SDK 的 `rc.exe` 编译资源脚本（不引入额外 crate、不依赖网络）；
//! - 找不到 `rc.exe` 时仅输出 `cargo:warning` 并跳过资源嵌入，不影响逻辑代码与单元测试编译；
//! - 版本号取自 `CARGO_PKG_VERSION`：数值版本如 `1.0.0-rc.1` → `1,0,0,0`，字符串版本保留后缀。

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// 在 PATH 与 Windows Kits 默认位置中查找 `rc.exe`（取最高 SDK 版本）。
fn find_rc() -> Option<PathBuf> {
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for key in ["ProgramFiles(x86)", "ProgramFiles", "WindowsSdkDir"] {
        if let Some(v) = env::var_os(key) {
            roots.push(PathBuf::from(v));
        }
    }
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for root in roots {
        let kits = root.join("Windows Kits").join("10").join("bin");
        let Ok(entries) = fs::read_dir(&kits) else {
            continue;
        };
        for ent in entries.flatten() {
            let ver_dir = ent.path();
            if !ver_dir.is_dir() {
                continue;
            }
            for arch in ["x64", "x86", "arm64"] {
                let rc = ver_dir.join(arch).join("rc.exe");
                if rc.is_file() {
                    let key: Vec<u32> = ent
                        .file_name()
                        .to_string_lossy()
                        .split('.')
                        .filter_map(|s| s.parse::<u32>().ok())
                        .collect();
                    let better = match &best {
                        Some((bk, _)) => key > *bk,
                        None => true,
                    };
                    if better {
                        best = Some((key, rc));
                    }
                    break;
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

fn parse_numeric_version(v: &str) -> [u16; 4] {
    let core = v.split(['-', '+']).next().unwrap_or(v);
    let mut out = [0u16; 4];
    for (i, part) in core.split('.').take(4).enumerate() {
        out[i] = part.parse::<u16>().unwrap_or(0);
    }
    out
}

fn rc_escape(s: &str) -> String {
    s.replace('"', "'")
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/apptime.ico");
    println!("cargo:rerun-if-changed=assets/apptime.manifest");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=rc.exe not found; skipping icon/version resource embedding");
        return;
    };
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let num = parse_numeric_version(&version);
    let icon = manifest_dir.join("assets").join("apptime.ico");
    let manifest = manifest_dir.join("assets").join("apptime.manifest");
    let rc_path_icon = icon.display().to_string().replace('\\', "/");
    let rc_path_manifest = manifest.display().to_string().replace('\\', "/");

    // (bin 名, OriginalFilename, 文件描述, 是否嵌入图标)
    let bins = [
        (
            "apptime",
            "apptime.exe",
            "AppTimeTracker 应用使用时间监测工具",
            true,
        ),
        (
            "apptime-cli",
            "apptime-cli.exe",
            "AppTimeTracker 命令行（存储校验/导入导出）",
            false,
        ),
    ];
    for (bin, orig, file_desc, with_icon) in bins {
        let rc_file = out_dir.join(format!("{bin}.rc"));
        let res_file = out_dir.join(format!("{bin}.res"));
        let mut rc = String::new();
        rc.push_str("#pragma code_page(65001)\n");
        if with_icon {
            rc.push_str(&format!("1 ICON \"{rc_path_icon}\"\n"));
        }
        rc.push_str(&format!("1 24 \"{rc_path_manifest}\"\n"));
        rc.push_str(&format!(
            "1 VERSIONINFO\n\
FILEVERSION {a},{b},{c},{d}\n\
PRODUCTVERSION {a},{b},{c},{d}\n\
FILEFLAGSMASK 0x3fL\n\
FILEFLAGS 0x0L\n\
FILEOS 0x40004L\n\
FILETYPE 0x1L\n\
FILESUBTYPE 0x0L\n\
BEGIN\n\
  BLOCK \"StringFileInfo\"\n\
  BEGIN\n\
    BLOCK \"080404b0\"\n\
    BEGIN\n\
      VALUE \"CompanyName\", \"AppTimeTracker contributors\"\n\
      VALUE \"FileDescription\", \"{fd}\"\n\
      VALUE \"FileVersion\", \"{v}\"\n\
      VALUE \"InternalName\", \"{bin}\"\n\
      VALUE \"LegalCopyright\", \"Copyright (c) 2026 AppTimeTracker contributors. Licensed under MIT OR Apache-2.0.\"\n\
      VALUE \"OriginalFilename\", \"{orig}\"\n\
      VALUE \"ProductName\", \"AppTimeTracker\"\n\
      VALUE \"ProductVersion\", \"{v}\"\n\
    END\n\
  END\n\
  BLOCK \"VarFileInfo\"\n\
  BEGIN\n\
    VALUE \"Translation\", 0x0804, 1200\n\
  END\n\
END\n",
            a = num[0],
            b = num[1],
            c = num[2],
            d = num[3],
            fd = rc_escape(file_desc),
            v = rc_escape(&version),
            bin = bin,
            orig = orig,
        ));
        if let Err(e) = fs::write(&rc_file, rc) {
            println!("cargo:warning=failed to write {rc_file:?}: {e}");
            continue;
        }
        let status = Command::new(&rc_exe)
            .arg("/nologo")
            .arg("/fo")
            .arg(&res_file)
            .arg(&rc_file)
            .status();
        match status {
            Ok(st) if st.success() => {
                println!("cargo:rustc-link-arg-bin={bin}={}", res_file.display());
            }
            Ok(st) => println!(
                "cargo:warning=rc.exe failed for bin {bin} (status {st}); resources not embedded"
            ),
            Err(e) => println!("cargo:warning=failed to run rc.exe for bin {bin}: {e}"),
        }
    }
}
