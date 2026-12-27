use reqwest::blocking::Client;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

pub const DEFAULT_HF_REPO: &str = "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17";

const MODEL_FILES: [(&str, u64); 2] = [("tokens.txt", 10_000), ("model.int8.onnx", 100_000_000)];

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

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .user_agent("rime-voice/0.1")
        .build()
        .map_err(|e| format!("创建下载客户端失败: {e}"))?;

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
    client: &Client,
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

    let total = resp.content_length();
    let part = dest.with_extension("part");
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

    if written < min_expected_bytes {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "下载文件大小异常（仅 {} 字节，预期至少 {} 字节）",
            written, min_expected_bytes
        ));
    }

    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&part, dest).map_err(|e| format!("重命名模型文件失败 ({}): {e}", dest.display()))?;
    Ok(written)
}
