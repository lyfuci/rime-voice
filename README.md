# rime-voice

面向 **Rime / 小狼毫** 及所有 Windows 应用的轻量级原生单文件语音输入伴侣（Rust + Win32）：

- **默认右 Alt 轻点开关**：按一下右 Alt 开始录音，再按一下停止并自动上屏；录音中按 `Esc` 取消。
- **不误触发菜单栏、不冲突组合键**：低级键盘钩子（`WH_KEYBOARD_LL`）只响应单独轻点右 Alt，`右 Alt + 其他键` 快捷键原样放行，并在纯轻点释放时注入菜单掩码键，防止激活记事本 / VS Code / 终端菜单栏。
- **单文件 `.exe`，零运行时依赖**：静态链接 `sherpa-onnx` 与 MSVC CRT，开机秒启、无黑框常驻系统托盘。
- **四套可热切 ASR 后端**：
  1. `local_sensevoice`（默认）：本地 CPU 离线 **SenseVoice-Small INT8**（约 228 MB，支持中 / 英 / 日，不占 GPU 显存）
  2. `gpustack`：本地 GPUStack **Qwen3-ASR**（OpenAI 兼容 `/v1/audio/transcriptions`）
  3. `openai`：OpenAI Whisper / GPT-4o-transcribe / Groq / 硅基流动等 OpenAI 兼容接口
  4. `gemini`：Google Gemini `generateContent` 原生音频理解转写
- **完整输入体验增强**：
  - 自定义热词与同音纠错表（`hotwords.tsv`，最长匹配优先 + 英文词边界保护 + 同步作为提示词传给云端/GPUStack）
  - 可选 LLM 润色开关（支持 OpenAI 兼容或 Gemini，去口语冗余词、补标点、超时自动回退原始转写）
  - 无焦点浮动状态条（实时音量条 + 录音时长）与内存合成提示音
  - 系统托盘一键切换后端 / 语言 / 润色 / 浮窗 / 提示音 / 开机自启

## 快速开始（Windows）

从 [Releases](https://github.com/lyfuci/rime-voice/releases) 下载 `rime-voice-windows-x64.exe`（可重命名为 `rime-voice.exe` 放到任意本地目录）。

### 1. 下载默认离线小模型（可选，若只用 GPUStack / OpenAI / Gemini 可跳过）

```powershell
.\rime-voice.exe download-model
```

默认下载 `SenseVoice-Small INT8` 到 `%APPDATA%\rime-voice\models\sense-voice-small\`（支持 `HF_ENDPOINT` 或 `--endpoint` 自定义镜像）。

### 2. 自检环境

```powershell
.\rime-voice.exe doctor
```

### 3. 启动常驻语音输入

直接双击 `rime-voice.exe`（无命令行窗口），右下角托盘出现麦克风图标即可：

- **右 Alt**：按一下开始录音，再按一下停止识别并上屏到当前光标处
- **Esc**：录音中取消本次输入（不会误关闭前台对话框）
- **右键/左键托盘图标**：热切识别后端、语言（自动 / 中文 / English / 日本語）、开关 LLM 润色、打开配置与热词表、设置开机自启

## 配置说明

配置文件位于 `%APPDATA%\rime-voice\config.toml`（首次运行自动生成）：

### 接入本地 GPUStack `qwen3-asr`

在托盘菜单将「识别后端」切为 **GPUStack (qwen3-asr)**，或编辑 `config.toml`：

```toml
[asr]
active_backend = "gpustack"

[asr.gpustack]
base_url = "http://127.0.0.1/v1"
model = "qwen3-asr"           # 改为你在 GPUStack 部署的实际模型名，例如 Qwen/Qwen3-ASR-1.7B
api_key = ""                  # 或通过环境变量 GPUSTACK_API_KEY 提供
api_key_env = "GPUSTACK_API_KEY"
timeout_sec = 30
send_hotwords_prompt = true
```

### 接入 OpenAI / Gemini 与 LLM 润色

- **OpenAI 兼容**：编辑 `[asr.openai]`（`base_url`、`model`、`api_key` 或 `OPENAI_API_KEY`）
- **Gemini**：编辑 `[asr.gemini]`（默认 `gemini-2.5-flash`，配置 `api_key` 或 `GEMINI_API_KEY`）
- **LLM 润色**：在 `[polish]` 配置 `provider = "openai_compatible"` 或 `"gemini"` 及模型/地址，然后在托盘一键开关。润色接口超时或失败时会自动回退到原始识别文本，不丢字。

### 热词与同音纠错表（`%APPDATA%\rime-voice\hotwords.tsv`）

UTF-8 编码，支持两种行格式：

```tsv
# 1. 错词<TAB>正确词：本地识别后自动替换，同时将正确词作为提示词传给 GPUStack / OpenAI / Gemini
Cloud Code	Claude Code
克劳德	Claude

# 2. 单列词：仅作为上下文热词提示传给 ASR / LLM
GPUStack
Qwen3-ASR
Rime
```

修改后在托盘点击「重新加载配置与热词」即生效。

## 命令行调试与自测

```powershell
# 查看系统可用麦克风
.\rime-voice.exe list-mics

# 对任意 WAV 文件跑端到端识别（可覆盖后端、语言与润色）
.\rime-voice.exe transcribe sample.wav --backend local_sensevoice --lang auto
.\rime-voice.exe transcribe sample.wav --backend gpustack --lang zh --polish
```

## 构建

- **Windows 原生构建（MSVC）**：
  ```powershell
  $env:RUSTFLAGS = "-C target-feature=+crt-static"
  cargo build --release
  ```
- **WSL2 交叉编译 Windows 单文件 `.exe`**：
  ```bash
  ./scripts/build-win.sh --release
  ```
- **运行单元测试**：
  ```bash
  cargo test
  ```
