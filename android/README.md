# LanSpeaker for Android

原生接收端适用于 Android 8.0 及以上。音响和麦克风可单独使用，也可以同时打开。

## 连接

1. 打开 Windows 版 LanSpeaker，让电脑和安卓手机连到同一局域网。
2. 在 Windows 主控台的「手机 / 平板扫码直连」中选「安卓 App」。如果显示多个地址，选择手机所在局域网对应的网卡地址。
3. 在手机 App 点「扫描配对码」，扫描主控台上的二维码。也可在电脑上点「复制」，将完整链接粘贴到手机 App 的地址栏。选择功能后点「开始音频会话」。首次扫码或使用麦克风时按 Android 提示授权。
4. 开始后可以锁屏。授权通知后可以从通知中停止，也可以回到 App 点「停止会话」。

换电脑、换局域网 IP 或更新证书后，从当前主控台重新扫码。若在 LanSpeaker 运行期间更换网络，先重启 Windows 版 LanSpeaker，更新证书涵盖的地址。手机使用二维码里的证书指纹验证 Windows 主控。麦克风音频会通过 Windows 端当前配置的虚拟麦克风输出，通话软件里应选择对应的 VB-Cable 输入设备。

旧版 Windows 主控台没有「安卓 App」选项时，先启动 LanSpeaker，可在项目根目录运行 `powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\android\New-LanSpeakerPairing.ps1` 生成兼容链接。如果改过 HTTP 端口，请传入 `-HttpPort`。

首版支持单机实时播放和麦克风回传。网页端的跨设备时钟同步和毫秒偏移校准没有移植到这版。实际锁屏效果和声学回声消除需在目标手机上验证。

## 构建与测试

使用 JDK 17、Android SDK 35（Build Tools 35.0.0）和 Gradle 8.11.1。可在 Android Studio 中打开 `android` 目录，也可运行：

```powershell
gradle -p android assembleDebug testDebugUnitTest
```

APK 位于 `android/app/build/outputs/apk/debug/app-debug.apk`。调试版 APK 用于本地试装。Gradle 可运行协议单元测试。可选的 Windows 对接测试使用 `LAN_SPEAKER_TEST_PAIRING` 指向正在运行的测试主控。

普通构建的 APK 可用于任意主控。仅在为自己的电脑制作预填版时，将配对链接保存到 `android/app/build/local-pairing/initial-pairing.txt`，并使用 `assembleDebug -PincludeLocalPairing=true`。
