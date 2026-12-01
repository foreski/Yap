# Build and (re)start Yap on your VPS. Uses only the OpenSSH and tar that ship with Windows/macOS/Linux.
# Usage: powershell -File deploy/push.ps1 -Server ubuntu@203.0.113.7 [-Domain chat.example.com]
# This deploys your own server; the official service is run from a private tree and is not in this repository.
# Works as root or as a user with passwordless sudo (Oracle/Ubuntu cloud images).
# Run deploy/vps-setup.sh on the VPS once before the first push.
param(
    [Parameter(Mandatory = $true)][string]$Server,
    [string]$Domain = "chat.example.com"
)
$ErrorActionPreference = "Stop"
$root = Resolve-Path "$PSScriptRoot/.."
$tmp = Join-Path ([IO.Path]::GetTempPath()) "yap-src.tgz"

# Ship source only: no build output and no local databases.
Push-Location $root
try {
    tar -czf $tmp --exclude=./target --exclude=./.git `
        --exclude=*.db --exclude=*.db-* `
        Cargo.toml Cargo.lock server deploy docs SECURITY.md README.md
} finally { Pop-Location }

scp $tmp "${Server}:/opt/yap/src.tgz"
$remote = @"
set -eu
S=""; [ "`$(id -u)" -eq 0 ] || S="sudo"
cd /opt/yap
rm -rf src && mkdir src && tar -xzf src.tgz -C src
cd src/deploy
`$S env YAP_DOMAIN=$Domain docker compose up -d --build
`$S docker image prune -f >/dev/null
`$S docker compose ps
"@
$remote -replace "`r", "" | ssh $Server "sh -s"
Remove-Item $tmp
Write-Host "Deployed. Check: https://$Domain/api/v1/health"
