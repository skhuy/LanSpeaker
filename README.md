# LanSpeaker Studio — 超低延迟多设备局域网立体声音响

[![License: MIT](https://img.shields.io/badge/License-MIT-orange.svg)](LICENSE)
![Platform: Windows 10/11](https://img.shields.io/badge/Platform-Windows%2010%2F11-blue.svg)
![Zero Mobile App](https://img.shields.io/badge/Client-iOS%20%2F%20Android%20%2F%20iPad%20%2F%20Browser-green.svg)

把你手边的 **iPhone、安卓手机、iPad 平板或另一台电脑**，变成 Windows 电脑的超低延迟无线立体声音响：
- **一键下载，解压即用**：Windows 端为单个绿色桌面应用（仅约 2.5 MB，无黑框控制台）；手机/平板无需安装任何 App，扫码打开网页即可播放，支持添加到手机桌面实现一键启动。
- **多设备人工组立体声**：支持同时连接多台手机/平板，在主控台零重连实时指定每台设备的 **左声道 (L)**、**右声道 (R)**、**立体声 (L+R)** 或 **单声道**，内置校准测试音与 `±1ms` 偏移微调消除回声。
- **4 档音质与码率平衡（秒切无需重连）**：
  - `母带 32-bit Float`（~3.1 Mbps）：零量化损失
  - `高解析 24-bit PCM`（~2.3 Mbps）：TPDF 抖动无损
  - `CD 无损 16-bit PCM`（~1.5 Mbps · **默认推荐**）：音质与多设备流畅度均衡
  - `极速省流 IMA-ADPCM`（~384 kbps）：仅占母带 1/8 带宽，弱网/多设备极稳
- **全声卡自动捕获 + Windows 系统音量联动**：自动跟踪 Windows 当前发声的声卡/虚拟通道，并实时响应 Windows 右下角任务栏音量滑块与静音按键。

---

## 一、一键下载与快速使用（普通用户）

1. 前往本仓库右侧 **[Releases](../../releases)** 页面，下载最新版压缩包（例如 `LanSpeaker-v1.0.0-win64.zip`）。
2. 解压到任意文件夹，直接双击 **`LanSpeaker.exe`** 即可弹出主控台窗口（无需安装任何运行库，基于 Windows 10/11 自带 WebView2）。
3. **局域网放行**：如手机扫码打不开网页，右键解压目录中的 **`allow_firewall.ps1`** -> **「使用 PowerShell 运行」**，放行局域网端口 `8765`。
4. **手机一键接入**：
   - 手机与电脑连在同一 Wi-Fi（优先 5GHz），扫码打开网页。
   - **添加到手机主屏幕**：iPhone Safari 点底部分享 ->「添加到主屏幕」；安卓浏览器点菜单 ->「添加到主屏幕 / 安装应用」。以后点桌面图标即可直连，轻触中央圆钮即可出声。

---

## 二、组合成左右声道立体声音响

1. 用两台或多台手机/平板同时扫主控台二维码连入。
2. 在主控台「已接入无线音响设备」卡片中：
   - 点击设备名称可自定义备注（自动记忆）。
   - 将左侧设备设为 **「左声道 L」**，右侧设备设为 **「右声道 R」**。
3. 点击左侧 **「同步节拍音 (L=R)」**，将两台设备并排放置试听，若有微弱重音，点击较慢设备的 **`-1` / `-5` ms** 微调直到两台声音完全重合。

---

## 三、从源码编译（开发者）

环境要求：Rust 工具链 + Windows 10/11（系统自带 Microsoft Edge WebView2 Runtime）。

```powershell
cargo test
cargo build --release
```

## 开源协议

本项目采用 **[MIT License](LICENSE)** 开源协议，可自由使用、修改与分发。
