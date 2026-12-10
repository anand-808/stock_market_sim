# Start the desk on Windows so your phone can reach it privately through Tailscale.
#
#   .\start_desk.ps1                      # http://<tailscale-ip>:8766 from your phone
#   .\start_desk.ps1 -Https               # https://<this-pc>.<tailnet>.ts.net (Tailscale serve)
#   .\start_desk.ps1 -Port 8790 -AllowLiveOrders
#
# - Needs Tailscale on this PC and on the phone, signed in to the same account:
#   https://tailscale.com/download
# - First run asks you to choose the desk's login (only a salted hash is kept, in
#   ~/.config/optionselling/desk_login.json, outside the project).
# - Listens ONLY on the Tailscale address (or on 127.0.0.1 behind Tailscale serve with -Https), so
#   nothing on your Wi-Fi or the internet can reach it.
# - The laptop desk is the one place paper trades live: the phone opens this desk, it keeps
#   nothing of its own. Its data is in .\data (not in git).
# - Windows must not sleep while the desk runs: keep the PC on the charger and set
#   "When plugged in, put my device to sleep" to Never (Settings > System > Power).
param(
    [int]$Port = 8766,
    [switch]$Https,
    [switch]$AllowLiveOrders
)
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if (-not (Get-Command python -ErrorAction SilentlyContinue)) {
    throw "Python is not on PATH. Install Python 3.11+ from https://www.python.org/downloads/"
}
$ts = Get-Command tailscale -ErrorAction SilentlyContinue
if (-not $ts -and (Test-Path "$env:ProgramFiles\Tailscale\tailscale.exe")) {
    $ts = Get-Command "$env:ProgramFiles\Tailscale\tailscale.exe"
}
if (-not $ts) {
    throw "Tailscale is not installed. Install it from https://tailscale.com/download, sign in, then run this again."
}
$ip = (& $ts.Source ip -4 | Select-Object -First 1)
if (-not $ip) { throw "Tailscale is not connected. Open Tailscale and sign in, then run this again." }

$loginFile = if ($env:OPTIONSELLING_DESK_LOGIN) { $env:OPTIONSELLING_DESK_LOGIN } else { Join-Path $HOME ".config\optionselling\desk_login.json" }
if (-not (Test-Path $loginFile) -and -not $env:OPTIONSELLING_DESK_PASSWORD_HASH) {
    Write-Host "First run: choose the login you'll use on your phone."
    $user = Read-Host "Username [desk]"
    if (-not $user) { $user = "desk" }
    python -m optionselling.cli set-login --username $user
    if (-not (Test-Path $loginFile)) { throw "No login was saved; the desk will not start without one." }
}

if (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) {
    throw "Port $Port is already in use. Pick another: .\start_desk.ps1 -Port 8790"
}
New-Item -ItemType Directory -Force data | Out-Null

$deskArgs = @("-m", "optionselling.cli", "ui", "--port", $Port, "--db", "data/desk.db", "--fill-days", "3")
if ($AllowLiveOrders) { $deskArgs += "--allow-live-orders" }
if ($Https) {
    # The desk listens on this PC only; Tailscale serve gives it an HTTPS address on your tailnet.
    $deskArgs += @("--host", "127.0.0.1")
    & $ts.Source serve --bg --https=443 "http://127.0.0.1:$Port" | Out-Null
    $name = (& $ts.Source status --json | ConvertFrom-Json).Self.DNSName.TrimEnd(".")
    Write-Host "Desk is starting. On your phone (Tailscale on) open:  https://$name"
    Write-Host "(Stop sharing it later with:  tailscale serve --https=443 off)"
} else {
    $deskArgs += @("--host", $ip)
    Write-Host "Desk is starting. On your phone (Tailscale on) open:  http://${ip}:$Port"
}
python @deskArgs
