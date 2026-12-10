# Run the desk on your cloud server from this laptop (Windows PowerShell, uses the ssh built into Windows).
#
#   .\cloud\server.ps1 -Server 1.2.3.4                    # install or update the desk (code from this branch)
#   .\cloud\server.ps1 -Server 1.2.3.4 -Domain mydesk.duckdns.org   # also switch to a chosen web address (remembered)
#   .\cloud\server.ps1 -Server 1.2.3.4 -Action senddata   # once: move this laptop's trades and history up
#   .\cloud\server.ps1 -Server 1.2.3.4 -Action backup     # copy the server's database down to .\data\server-backups
#   .\cloud\server.ps1 -Server 1.2.3.4 -Action logs       # the desk's last log lines
#   .\cloud\server.ps1 -Server 1.2.3.4 -Action ssh        # a terminal on the server
#
# -Key is the private SSH key you made for the server (default: ~\.ssh\oracle_desk).
# Only committed code is sent (git archive), never .\data, tokens or logins, unless -Action senddata.
param(
    [Parameter(Mandatory = $true)][string]$Server,
    [ValidateSet("deploy", "senddata", "backup", "logs", "ssh")][string]$Action = "deploy",
    [string]$Key = (Join-Path $HOME ".ssh\oracle_desk"),
    [string]$User = "ubuntu",
    [ValidatePattern("^$|^[a-z0-9][a-z0-9.-]*[a-z0-9]$")][string]$Domain = ""
)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

if (-not (Test-Path $Key)) { throw "SSH key not found: $Key (see cloud\README.md, step 1)" }
$target = "$User@$Server"
$sshOpts = @("-i", $Key, "-o", "StrictHostKeyChecking=accept-new", "-o", "ServerAliveInterval=30")

function Invoke-Remote([string]$command, [switch]$Tty) {
    $opts = $sshOpts
    if ($Tty) { $opts = $opts + "-t" }
    & ssh @opts $target $command
    if ($LASTEXITCODE -ne 0) { throw "the command on the server failed (exit $LASTEXITCODE)" }
}

function Send-File([string]$local, [string]$remote) {
    & scp @sshOpts $local "${target}:$remote"
    if ($LASTEXITCODE -ne 0) { throw "upload of $local failed" }
}

switch ($Action) {
    "deploy" {
        $dirty = git status --porcelain -- optionselling cloud pyproject.toml
        if ($dirty) { Write-Warning "Uncommitted changes are NOT sent (only the last commit is):`n$($dirty -join "`n")" }
        $commit = git rev-parse --short HEAD
        $bundle = Join-Path $env:TEMP "desk-code.tar.gz"
        git archive --format=tar.gz -o $bundle HEAD optionselling cloud pyproject.toml
        if ($LASTEXITCODE -ne 0) { throw "git archive failed" }
        Write-Host "Sending code at commit $commit to $Server ..."
        Send-File $bundle "/tmp/desk-code.tar.gz"
        Remove-Item $bundle
        $setup = 'sudo bash /tmp/desk-code/cloud/server_setup.sh'
        if ($Domain) { $setup = 'sudo DESK_DOMAIN=' + $Domain.ToLower() + ' bash /tmp/desk-code/cloud/server_setup.sh' }
        Invoke-Remote -Tty ('set -e; rm -rf /tmp/desk-code; mkdir -p /tmp/desk-code; tar -xzf /tmp/desk-code.tar.gz -C /tmp/desk-code; rm -f /tmp/desk-code.tar.gz; ' + $setup)
    }
    "senddata" {
        if (-not (Test-Path "data\desk.db")) { throw "no data\desk.db on this laptop" }
        Write-Host "This REPLACES the server's database and paper trades with this laptop's."
        Write-Host "(The server's current files are kept on the server in data/replaced-<time>/.)"
        Write-Host "Stop the laptop desk first, so its last trades are in the file."
        if ((Read-Host "Type REPLACE to go on") -ne "REPLACE") { Write-Host "Nothing sent."; return }
        $stage = Join-Path $env:TEMP "desk-data"
        if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
        New-Item -ItemType Directory $stage | Out-Null
        # A consistent copy of the database even if it is open (SQLite backup), plus the paper-trading session.
        python -c "import sqlite3, sys; s = sqlite3.connect(sys.argv[1]); d = sqlite3.connect(sys.argv[2]); s.backup(d); d.close(); s.close()" "data\desk.db" (Join-Path $stage "desk.db")
        if ($LASTEXITCODE -ne 0) { throw "could not copy data\desk.db" }
        if (Test-Path "data\desk.session.pickle") { Copy-Item "data\desk.session.pickle" $stage }
        $bundle = Join-Path $env:TEMP "desk-data.tar.gz"
        tar -czf $bundle -C $stage .
        if ($LASTEXITCODE -ne 0) { throw "tar failed" }
        Send-File $bundle "/tmp/desk-data.tar.gz"
        Remove-Item $bundle; Remove-Item -Recurse -Force $stage
        Invoke-Remote 'set -e; d=/opt/optionselling/data; s=$(date +%Y%m%d-%H%M%S); sudo systemctl stop optionselling-exits optionselling-desk; sudo mkdir -p $d/replaced-$s; for f in desk.db desk.db-wal desk.db-shm desk.session.pickle; do if [ -e $d/$f ]; then sudo mv $d/$f $d/replaced-$s/; fi; done; sudo tar -xzf /tmp/desk-data.tar.gz -C $d; rm -f /tmp/desk-data.tar.gz; sudo chown -R desk:desk $d; sudo systemctl start optionselling-desk optionselling-exits; echo Data replaced. The old files are in $d/replaced-$s'
    }
    "backup" {
        $dir = Join-Path $repo "data\server-backups"
        New-Item -ItemType Directory -Force $dir | Out-Null
        $file = Join-Path $dir ("desk-" + (Get-Date -Format "yyyyMMdd-HHmmss") + ".db")
        Invoke-Remote 'set -e; sudo sqlite3 /opt/optionselling/data/desk.db ''.backup /tmp/desk-backup.db''; sudo chown $(id -un) /tmp/desk-backup.db'
        & scp @sshOpts "${target}:/tmp/desk-backup.db" $file
        if ($LASTEXITCODE -ne 0) { throw "download failed" }
        Invoke-Remote 'rm -f /tmp/desk-backup.db'
        Write-Host "Saved $file"
    }
    "logs" { Invoke-Remote 'sudo journalctl -u optionselling-desk -n 60 --no-pager' }
    "ssh" { & ssh @sshOpts $target }
}
