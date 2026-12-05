fn main() {
    // Without any `rerun-if-changed` line Cargo reruns this script — and so
    // recompiles the crate — whenever *any* file in the package changes,
    // including pdfbull.log and the other files written next to Cargo.toml.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=PDFbull.ico");
    println!("cargo:rerun-if-changed=models/PP-OCRv6_small_det.onnx");
    println!("cargo:rerun-if-changed=models/PP-OCRv6_small_rec.onnx");
    println!("cargo:rerun-if-changed=models/ppocrv6_dict.txt");

    if std::env::var_os("CARGO_FEATURE_EMBED_OCR_MODELS").is_some() {
        ensure_ocr_models();
    }

    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        println!("cargo:rustc-link-arg=/STACK:8388608");
        let mut res = winresource::WindowsResource::new();
        res.set("FileDescription", "PDFbull Document Reader");
        res.set("ProductName", "PDFbull");
        res.set("OriginalFilename", "pdfbull.exe");
        res.set("LegalCopyright", "Copyright (c)");

        // Ensure you generate a PDFbull.ico file before uncommenting the below line:
        res.set_icon("PDFbull.ico");
        // Note: `gpui-kit 0.11.0` links `gpui-pre`'s `gpui.lib`, which already
        // embeds `gpui.manifest.xml` (`PerMonitorV2`, `SegmentHeap`, Common
        // Controls v6) as `RT_MANIFEST`. Adding a second manifest here causes
        // `CVTRES : fatal error CVT1100: duplicate resource. type:MANIFEST`.

        if let Err(e) = res.compile() {
            println!("cargo:warning=Failed to compile Windows resources: {e}");
        }
    }
}

fn ensure_ocr_models() {
    let models_dir = std::path::Path::new("models");
    let out_dir = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").expect("OUT_DIR must be set by Cargo"),
    );

    let models = [
        (
            "PDFBULL_DET_MODEL",
            "PP-OCRv6_small_det.onnx",
            "https://raw.githubusercontent.com/ShareX/ShareX/develop/ShareX.OCR/Models/PP-OCRv6_small_det/inference.onnx",
            "d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e",
        ),
        (
            "PDFBULL_REC_MODEL",
            "PP-OCRv6_small_rec.onnx",
            "https://raw.githubusercontent.com/ShareX/ShareX/develop/ShareX.OCR/Models/PP-OCRv6_small_rec/inference.onnx",
            "5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634",
        ),
    ];

    for (env_var, name, url, expected_sha256) in models {
        let local_src = models_dir.join(name);
        let resolved = if local_src.is_file() {
            let actual = sha256_file(&local_src).unwrap_or_else(|e| {
                panic!(
                    "Failed to hash local OCR model '{}': {e}",
                    local_src.display()
                )
            });
            if actual != expected_sha256 {
                panic!(
                    "SHA-256 mismatch for local OCR model '{}': expected {expected_sha256}, got {actual}",
                    local_src.display()
                );
            }
            std::fs::canonicalize(&local_src).unwrap_or(local_src)
        } else {
            let dest = out_dir.join(name);
            let valid_cached =
                dest.is_file() && sha256_file(&dest).is_ok_and(|actual| actual == expected_sha256);

            if !valid_cached {
                if dest.exists() {
                    let _ = std::fs::remove_file(&dest);
                }
                println!("cargo:warning=Downloading missing OCR model '{name}'...");
                let curl_cmd = if cfg!(windows) { "curl.exe" } else { "curl" };
                let status = std::process::Command::new(curl_cmd)
                    .arg("-fsSL")
                    .arg("-o")
                    .arg(&dest)
                    .arg(url)
                    .status()
                    .unwrap_or_else(|e| {
                        panic!("Could not execute {curl_cmd} to download '{name}': {e}")
                    });

                if !status.success() {
                    let _ = std::fs::remove_file(&dest);
                    panic!("Failed to download '{name}' from {url} (exit status: {status})");
                }

                let actual = sha256_file(&dest).unwrap_or_else(|e| {
                    let _ = std::fs::remove_file(&dest);
                    panic!("Failed to hash downloaded OCR model '{name}': {e}");
                });
                if actual != expected_sha256 {
                    let _ = std::fs::remove_file(&dest);
                    panic!(
                        "SHA-256 mismatch for downloaded OCR model '{name}' from {url}: \
                         expected {expected_sha256}, got {actual}"
                    );
                }
            }
            std::fs::canonicalize(&dest).unwrap_or(dest)
        };
        println!("cargo:rustc-env={env_var}={}", resolved.display());
    }
}

fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    let data = std::fs::read(path)?;
    let digest = sha256_bytes(&data);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 64];
        let (words, _) = chunk.as_chunks::<4>();
        for (i, word) in words.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}
