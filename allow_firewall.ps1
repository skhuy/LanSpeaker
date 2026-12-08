param(
    [int]$Port = 8765
)

$isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "正在请求管理员权限以添加 Windows 防火墙局域网放行规则..." -ForegroundColor Cyan
    Start-Process powershell.exe -Verb RunAs -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Port $Port"
    exit 0
}

$ruleName = "LanSpeaker TCP $Port"
Get-NetFirewallRule -DisplayName $ruleName -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction SilentlyContinue

New-NetFirewallRule `
    -DisplayName $ruleName `
    -Direction Inbound `
    -Protocol TCP `
    -LocalPort $Port `
    -Action Allow `
    -Profile Private,Domain `
    -Description "Allow LAN devices to connect to LanSpeaker audio server" | Out-Null

Write-Host "已成功放行 TCP 端口 $Port (专用/域网络)！现在手机和平板可以通过局域网访问 LanSpeaker。" -ForegroundColor Green
Read-Host "按回车键退出"
