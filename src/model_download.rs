use crate::net::build_http_client;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_HF_REPO: &str = "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17";

// Actual sizes: tokens.txt = ~316 KB, model.int8.onnx = ~228 MB.
const MODEL_FILES: [(&str, u64); 2] = [("tokens.txt", 200_000), ("model.int8.onnx", 100_000_000)];

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn resolve_hf_endpoint(override_endpoint: Option<&str>) -> String {
    if let Some(ep) = override_endpoint {
        let trimmed = ep.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(env_ep) = std::env::var("HF_ENDPOINT") {
        let trimmed = env_ep.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "https://hf-mirror.com".to_string()
}

pub fn download_sensevoice_model(
    target_dir: &Path,
    endpoint_override: Option<&str>,
    force: bool,
) -> Result<(), String> {
    fs::create_dir_all(target_dir)
        .map_err(|e| format!("创建模型目录失败 ({}): {e}", target_dir.display()))?;

    let primary = resolve_hf_endpoint(endpoint_override);
    let mut endpoints = vec![primary.clone()];
    if endpoint_override.is_none() && primary != "https://huggingface.co" {
        endpoints.push("https://huggingface.co".to_string());
    }

    for (file_name, min_expected_bytes) in MODEL_FILES {
        let dest = target_dir.join(file_name);
        if !force && dest.is_file() {
            if let Ok(meta) = fs::metadata(&dest) {
                if meta.len() >= min_expected_bytes {
                    println!(
                        "[已存在] {} ({:.1} MB)",
                        dest.display(),
                        meta.len() as f64 / 1_048_576.0
                    );
                    continue;
                }
            }
        }

        let mut last_err = String::new();
        let mut ok = false;
        for ep in &endpoints {
            let url = format!("{ep}/{DEFAULT_HF_REPO}/resolve/main/{file_name}");
            println!("[下载中] {url}");
            // Use connect timeout + idle read timeout (no hard total cap that aborts slow links).
            let client = build_http_client(&url, None, Some(Duration::from_secs(20)))?;
            match download_file_atomic(&client, &url, &dest, min_expected_bytes) {
                Ok(bytes) => {
                    println!(
                        "[完成]   {} ({:.1} MB)",
                        dest.display(),
                        bytes as f64 / 1_048_576.0
                    );
                    ok = true;
                    break;
                }
                Err(e) => {
                    eprintln!("[重试]   从 {ep} 下载 {file_name} 失败：{e}");
                    last_err = e;
                }
            }
        }
        if !ok {
            return Err(format!("下载 {file_name} 失败：{last_err}"));
        }
    }

    Ok(())
}

fn download_file_atomic(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    min_expected_bytes: u64,
) -> Result<u64, String> {
    let mut resp = client
        .get(url)
        .send()
        .map_err(|e| format!("网络请求失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.starts_with("text/html") {
        return Err(format!("服务端返回 HTML 页面而非模型文件 ({content_type})"));
    }

    let total = resp.content_length();
    let part = dest.with_extension("part");
    let mut guard = TempFileGuard::new(part.clone());
    let mut file =
        File::create(&part).map_err(|e| format!("创建临时文件失败 ({}): {e}", part.display()))?;

    let mut buf = [0u8; 64 * 1024];
    let mut written: u64 = 0;
    let mut next_report: u64 = 16 * 1024 * 1024;
    loop {
        let n = resp
            .read(&mut buf)
            .map_err(|e| format!("读取下载流失败: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        written += n as u64;
        if written >= next_report {
            if let Some(tot) = total {
                println!(
                    "         已下载 {:.1} / {:.1} MB ({:.0}%)",
                    written as f64 / 1_048_576.0,
                    tot as f64 / 1_048_576.0,
                    written as f64 * 100.0 / tot.max(1) as f64
                );
            } else {
                println!("         已下载 {:.1} MB", written as f64 / 1_048_576.0);
            }
            next_report += 16 * 1024 * 1024;
        }
    }
    file.flush().map_err(|e| format!("刷新临时文件失败: {e}"))?;
    drop(file);

    if let Some(expected) = total {
        if written != expected {
            return Err(format!(
                "下载不完整（实际 {} 字节，Content-Length {} 字节）",
                written, expected
            ));
        }
    }
    if written < min_expected_bytes {
        return Err(format!(
            "下载文件大小异常（仅 {} 字节，预期至少 {} 字节）",
            written, min_expected_bytes
        ));
    }

    if let Err(first_err) = fs::rename(&part, dest) {
        if dest.exists() {
            let _ = fs::remove_file(dest);
            fs::rename(&part, dest)
                .map_err(|e| format!("替换模型文件失败 ({}): {e}", dest.display()))?;
        } else {
            return Err(format!(
                "重命名模型文件失败 ({}): {first_err}",
                dest.display()
            ));
        }
    }
    guard.disarm();
    Ok(written)
}
