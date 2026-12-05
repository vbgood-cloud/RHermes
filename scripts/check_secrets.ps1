# Scan git-tracked files for likely real credentials.
#
# Purpose: local pre-commit / CI guard. Only scans the working tree of tracked
# text files; it does NOT read git history. Rotate any leaked key and purge
# history separately (git filter-repo / BFG).
#
# Usage: pwsh ./scripts/check_secrets.ps1

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

# Decode git output as UTF-8 so non-ASCII paths survive on Windows PowerShell 5.1.
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$patterns = @(
    @{ Name = 'OpenAI/DeepSeek-style key'; Regex = 'sk-[A-Za-z0-9_-]{24,}' },
    @{ Name = 'GitHub token';              Regex = 'gh[pousr]_[A-Za-z0-9]{36,}' },
    @{ Name = 'AWS access key';            Regex = 'AKIA[0-9A-Z]{16}' },
    @{ Name = 'Slack token';               Regex = 'xox[baprs]-[A-Za-z0-9-]{20,}' }
)

# Allow placeholders / examples / already-redacted values.
$allow = 'xxxx|example|placeholder|redacted|<[^>]+>|\*{4,}'
$skipExt = '(?i)\.(png|jpg|jpeg|gif|ico|zip|gz|exe|dll|wasm|pdf|pptx|lock|bin)$'

$violations = @()
$files = @(git -c core.quotepath=false ls-files)
foreach ($file in $files) {
    try {
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { continue }
    } catch {
        continue
    }
    if ($file -match $skipExt) { continue }

    $lines = @(Get-Content -LiteralPath $file -Encoding UTF8 -ErrorAction SilentlyContinue)
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $line = [string]$lines[$i]
        if ($line -match $allow) { continue }
        foreach ($p in $patterns) {
            if ($line -match $p.Regex) {
                $violations += [PSCustomObject]@{
                    File = $file
                    Line = $i + 1
                    Kind = $p.Name
                }
            }
        }
    }
}

if ($violations.Count -gt 0) {
    $violations | Format-Table -AutoSize
    Write-Error "Found $($violations.Count) likely real credential(s); use env vars or placeholders instead."
    exit 1
}

Write-Host "OK: no likely credentials found (scanned $($files.Count) tracked files)"
