# Copies the WezTerm config into the home folder. Needs WezTerm and PowerShell 7;
# Opening a file:line link also needs Neovim.
# Usage: pwsh -File install.ps1

$ErrorActionPreference = 'Stop'

$dst = Join-Path $env:USERPROFILE '.wezterm.lua'
if (Test-Path $dst) { Copy-Item $dst "$dst.bak" -Force; Write-Host "old config kept as $dst.bak" }
Copy-Item (Join-Path $PSScriptRoot '.wezterm.lua') $dst -Force
Write-Host "copied config to $dst"

# Command marks, copy last output, session contents, ask-the-agent and settings
$extras = Join-Path $env:USERPROFILE '.config\wezterm'
New-Item -ItemType Directory -Force $extras | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'extras\*') $extras -Force
Write-Host "copied extras to $extras"

$line = '. "$HOME\.config\wezterm\shell-integration.ps1"'
New-Item -ItemType Directory -Force (Split-Path $PROFILE) | Out-Null
if (-not (Test-Path $PROFILE) -or -not (Select-String -LiteralPath $PROFILE -SimpleMatch $line -Quiet)) {
    Add-Content -LiteralPath $PROFILE -Value $line
    Write-Host "added command marks to $PROFILE"
}
