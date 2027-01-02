# rime-voice

面向 **Rime / 小狼毫** 及所有 Windows 应用的轻量级原生单文件语音输入伴侣（Rust + Win32）：

> 让 AI 代理替你安装：把本仓库链接 `https://github.com/lyfuci/rime-voice` 发给它，让它按下文「[给 AI 代理的安装流程](#给-ai-代理的安装流程)」执行。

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
  - 可选桌面悬浮球（设置向导或托盘菜单一键开启，不抢焦点，左键点击即开/停录音、自由拖动记忆位置、右键取消或开菜单）
  - 系统托盘一键切换后端 / 语言 / 润色 / 浮窗 / 悬浮球 / 提示音 / 开机自启

## 快速开始（Windows）

### 方式 A：PowerShell 一行自动安装（推荐）

自动下载最新 Release、校验 SHA256、安装到 `%LOCALAPPDATA%\Programs\rime-voice\rime-voice.exe`、拉取默认离线模型、运行自检并自动启动（启动时底部会弹出 3 秒「已就绪」浮窗提示，右下角出现蓝色麦克风托盘图标；Win11 可能折叠在 `^` 区域内，可拖出常驻）：

```powershell
irm https://raw.githubusercontent.com/lyfuci/rime-voice/main/scripts/install.ps1 | iex
```

### 方式 B：手动下载单文件

1. 从 [Releases](https://github.com/lyfuci/rime-voice/releases) 下载 `rime-voice-windows-x64.exe`，重命名为 `rime-voice.exe` 放到本地固定目录（例如 `%LOCALAPPDATA%\Programs\rime-voice\`，避免放临时目录或 WSL UNC 路径导致开机自启失效）。
2. 如使用默认本地离线小模型，在 PowerShell 执行一次下载（约 228 MB，若只连 GPUStack / OpenAI / Gemini 可跳过）：
   ```powershell
   .\rime-voice.exe download-model
   ```
3. 自检与启动：
   ```powershell
   .\rime-voice.exe doctor
   Start-Process .\rime-voice.exe
   ```

启动后右下角托盘出现麦克风图标即可使用：

- **右 Alt**：按一下开始录音，再按一下停止识别并上屏到当前光标处
- **Esc**：录音中取消本次输入（不会误关闭前台对话框）
- **右键 / 左键托盘图标**：热切识别后端、语言（自动 / 中文 / English / 日本語）、开关 LLM 润色、开启/关闭桌面悬浮球、打开配置与热词表、设置开机自启
- **可选桌面悬浮球**：如果不方便按快捷键，可在图形配置向导或托盘菜单勾选「显示桌面悬浮球」——左键点一下直接开始/停止录音（不抢当前输入框焦点），按住拖动可自由停靠并记住位置，录音中右键取消 / 空闲时右键唤出菜单

## 配置说明

### 推荐：图形配置向导（一键套用服务商预设）

不用手改 TOML——右键/左键托盘图标点击 **「图形配置向导（浏览器打开）...」**（或在命令行运行 `rime-voice.exe config`），即可在本地浏览器页面里：

- 一键切换并预填常用服务商：**本地离线 SenseVoice**、**本机 GPUStack (`qwen3-asr`)**、**Google AI Studio (`Gemini 2.5 Flash`)**、**OpenAI 官方**、**Groq (`Whisper Turbo`)**、**硅基流动 (国内直连)**；
- 附带各家 API Key 获取直达链接与实时填写状态提示；
- 一键配置可选 **LLM 润色** 与直接编辑 **热词纠错表 (`hotwords.tsv`)**；
- 点击 **「测试当前后端」** 立刻验证模型或 API Key 连通性，点击 **「保存并立即生效」** 自动热重载托盘程序。

> 配置向导仅监听本机随机端口 `127.0.0.1:<随机端口>` 且带一次性会话 Token 保护，不对外暴露。

### 手动编辑配置文件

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

## 给 AI 代理的安装流程

当用户要求「帮我安装 `lyfuci/rime-voice`」时，按以下 5 步执行（支持 Windows 本机或从 WSL2 调用 Windows PowerShell）：

### 1. 确认目标环境与偏好

- 确认目标机器是 **Windows x64**（本工具不依赖 Rime 内部接口，可与小狼毫、微软拼音或任意输入法并行运行）。
- 向用户确认两个可选项（如用户未说明，默认装离线小模型、不私自写入开机自启）：
  1. 默认识别后端：本地 CPU 离线 `SenseVoice-Small`（约 228 MB，推荐默认）还是直接连 GPUStack / OpenAI / Gemini？
  2. 是否需要开启「开机自动启动」并立即启动托盘进程？

### 2. 下载并校验安装到固定 NTFS 目录

**务必安装到 Windows 本地 NTFS 固定目录 `%LOCALAPPDATA%\Programs\rime-voice\rime-voice.exe`**（不要留在 `%TEMP%` 或 `\\wsl.localhost\...`，否则 Windows 开机自启时 WSL 尚未启动会失败）：

```powershell
$dir = Join-Path $env:LOCALAPPDATA "Programs\rime-voice"
$script = Join-Path $env:TEMP "install-rime-voice.ps1"
Invoke-WebRequest -Uri "https://raw.githubusercontent.com/lyfuci/rime-voice/main/scripts/install.ps1" -OutFile $script -UseBasicParsing
# 安装脚本默认自动启动托盘；如需跳过本地模型下载加 -SkipModel；如需暂不启动加 -NoStart；如需开机自启加 -AutoStart
powershell -ExecutionPolicy Bypass -File $script -InstallDir $dir
Remove-Item -Force $script -ErrorAction SilentlyContinue
```

> 若从 WSL2 操作，通过 `/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile -Command '...' < /dev/null` 执行以上命令。

### 3. 按需修改配置与热词表

- 配置文件：`%APPDATA%\rime-voice\config.toml`
- 热词表：`%APPDATA%\rime-voice\hotwords.tsv`
- 如用户需要接本地 GPUStack `qwen3-asr`，将 `[asr].active_backend` 设为 `"gpustack"`，并按实际服务填写 `[asr.gpustack]` 的 `base_url`、`model` 与 `api_key`（或 `api_key_env`）。

### 4. 运行验真

```powershell
& "$env:LOCALAPPDATA\Programs\rime-voice\rime-voice.exe" doctor
```

预期检查项：
- `配置文件` 和 `热词表` 路径均存在且解析无报错；
- 使用本地后端时 `本地模型 : 已就绪`；
- `默认麦克风` 能检测到真实输入设备（若输出 `<未检测到>`，提示用户在 Windows 隐私设置开启麦克风权限）。

### 5. 启动与交接

```powershell
Start-Process "$env:LOCALAPPDATA\Programs\rime-voice\rime-voice.exe"
```

启动后提示用户：右下角托盘出现蓝色麦克风图标即就绪；在任意输入框按一下 **右 Alt** 开始说话、再按一下 **右 Alt** 结束并上屏，按 **Esc** 取消。

### 常见排错

| 现象 | 原因与处理 |
| --- | --- |
| 按右 Alt 没反应 | 检查托盘是否运行、热键是否被其他软件（如 PowerToys/AutoHotkey）全局拦截；若目标窗口以管理员权限运行，需以管理员身份启动 `rime-voice.exe` |
| 下载模型很慢或失败 | 设置环境变量 `HF_ENDPOINT=https://hf-mirror.com` 或配置代理后重跑 `rime-voice.exe download-model` |
| 切到 GPUStack 报连接失败 | 确认 GPUStack 服务已启动，核对 `config.toml` 中 `[asr.gpustack].base_url` 与已部署的模型名 |
| 特定软件内粘贴异常 | 在 `config.toml` 中将 `[general].inject_mode` 改为 `"clipboard"` 或 `"send_input"` 后在托盘点「重新加载配置与热词」 |

### 升级与卸载

- **升级**：重新运行「方式 A」安装命令即可自动停旧进程、校验替换并保留你的 `config.toml` 与 `hotwords.tsv`。
- **卸载（先问用户）**：托盘退出程序 → 删除注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\RimeVoice`（如有）→ 删除 `%LOCALAPPDATA%\Programs\rime-voice\` 与 `%APPDATA%\rime-voice\`。

## 构建

- **Windows 原生构建（MSVC）**：
  ```powershell
  $env:RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=/DEFAULTLIB:libcmt.lib -C link-arg=/NODEFAULTLIB:msvcrt.lib"
  cargo build --release --target x86_64-pc-windows-msvc
  ```
- **WSL2 交叉编译 Windows 单文件 `.exe`**：
  ```bash
  ./scripts/build-win.sh --release
  ```
- **运行单元测试**：
  ```bash
  cargo test
  ```
