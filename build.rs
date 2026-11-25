//! 在构建期用 `src/brand.rs` 的程序化矢量渲染生成 ICO，作为 ID 1 图标资源链接进 exe。
//! 仓库里不再保存位图图标：窗口/托盘图标运行期渲染，exe 图标构建期渲染，三者同源。
//!
//! 资源编译使用 GNU `windres`（MinGW/binutils 自带，需在 PATH 中）；
//! 未安装时只给出 warning，不阻断构建（此时仅 exe 文件图标缺失）。

#[path = "src/brand.rs"]
mod brand;

use std::path::PathBuf;
use std::process::Command;

/// ICO 包含的尺寸：任务栏/资源管理器常用档位，256 供大图标视图。
const SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn main() {
    println!("cargo:rerun-if-changed=src/brand.rs");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = out.join("deskkeeper.ico");
    if let Err(e) = std::fs::write(&ico, build_ico(&SIZES)) {
        println!("cargo:warning=写入生成图标失败: {e}");
        return;
    }

    let rc = out.join("deskkeeper_res.rc");
    // .rc 里反斜杠是转义符，统一改用正斜杠（windres 在 Windows 上可识别）。
    let ico_slashes = ico.display().to_string().replace('\\', "/");
    let rc_content = format!("1 ICON \"{ico_slashes}\"\n");
    if let Err(e) = std::fs::write(&rc, rc_content) {
        println!("cargo:warning=写入 rc 失败: {e}");
        return;
    }

    let obj = out.join("deskkeeper_res.o");
    let windres = std::env::var_os("WINDRES").unwrap_or_else(|| "windres".into());
    let mut cmd = Command::new(&windres);
    // windres 是控制台程序：构建终端已带控制台时无影响，但在无控制台的构建宿主
    // （IDE 后台构建等）里会短暂闪出一个黑框。构建期统一用 CREATE_NO_WINDOW。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let status = cmd
        .arg("-O")
        .arg("coff")
        .arg(format!("-I{}", manifest.display()))
        .arg("-o")
        .arg(&obj)
        .arg(&rc)
        .status();
    match status {
        Ok(s) if s.success() && obj.exists() => {
            println!("cargo:rustc-link-arg={}", obj.display());
            println!("cargo:warning=已链接 exe 图标资源（windres）");
        }
        Ok(s) => println!(
            "cargo:warning=windres 退出码 {:?}，exe 图标未嵌入",
            s.code()
        ),
        Err(e) => {
            println!("cargo:warning=未找到 windres（{e}），exe 图标未嵌入；可设置 WINDRES 环境变量")
        }
    }
}

/// 组装 ICO：每帧使用 32bpp DIB + 1bpp AND 掩码（不依赖 PNG 编码器）。
fn build_ico(sizes: &[u32]) -> Vec<u8> {
    let frames: Vec<Vec<u8>> = sizes.iter().map(|&s| dib_frame(s)).collect();
    let header_len = 6 + 16 * sizes.len();
    let mut out = Vec::with_capacity(header_len + frames.iter().map(|f| f.len()).sum::<usize>());
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());

    let mut offset = header_len as u32;
    for (i, &size) in sizes.iter().enumerate() {
        let dim = if size >= 256 { 0 } else { size as u8 };
        out.push(dim);
        out.push(dim);
        out.push(0); // palette
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(frames[i].len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += frames[i].len() as u32;
    }
    for frame in frames {
        out.extend_from_slice(&frame);
    }
    out
}

/// 单帧：BITMAPINFOHEADER + 自下而上的 BGRA 像素 + AND 掩码。
fn dib_frame(size: u32) -> Vec<u8> {
    let (_, _, rgba) = brand::render(size);
    let w = size as usize;
    let mask_stride = w.div_ceil(16) * 2;
    let image_bytes = w * w * 4;
    let mask_bytes = mask_stride * w;
    let mut out = Vec::with_capacity(40 + image_bytes + mask_bytes);

    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((size as i32) * 2).to_le_bytes()); // biHeight（含掩码）
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(image_bytes as u32).to_le_bytes());
    for _ in 0..4 {
        out.extend_from_slice(&0u32.to_le_bytes()); // x/y ppm、clrUsed、clrImportant
    }

    for y in (0..w).rev() {
        for x in 0..w {
            let i = (y * w + x) * 4;
            out.push(rgba[i + 2]);
            out.push(rgba[i + 1]);
            out.push(rgba[i]);
            out.push(rgba[i + 3]);
        }
    }

    // AND 掩码：1 表示透明（Windows 主要看 alpha，掩码用于兼容旧路径）。
    let mut mask = vec![0u8; mask_bytes];
    for y in 0..w {
        let row = (w - 1 - y) * mask_stride;
        for x in 0..w {
            if rgba[(y * w + x) * 4 + 3] < 128 {
                mask[row + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    out.extend_from_slice(&mask);
    out
}
