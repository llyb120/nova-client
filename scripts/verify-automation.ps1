# Automation regression checks for Nova (6 browser_* + 5 jianlai_* + Lyra/MCP orchestration).
# Runs all Node and Rust automation unit/E2E tests (no --ignored real-desktop input tests).
[CmdletBinding()]
param(
    [switch]$InstallDependencies,
    [switch]$FullBuild
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

function Invoke-Checked {
    param([string]$Command, [string[]]$CommandArguments)
    Write-Host ("> " + $Command + " " + ($CommandArguments -join ' '))
    & $Command @CommandArguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Command failed with exit code $LASTEXITCODE; validation is not complete."
    }
}

foreach ($command in @('node', 'cargo')) {
    if (!(Get-Command $command -ErrorAction SilentlyContinue)) {
        throw "Required executable not found: $command"
    }
}
if ($InstallDependencies -or $FullBuild) {
    if (!(Get-Command 'npm.cmd' -ErrorAction SilentlyContinue)) {
        throw "Required executable not found: npm.cmd"
    }
}

# Save and temporarily clear NOVA_AUTOMATION_MCP_* env vars so automation_mcp tests run hermetically.
$savedMcpEnv = @{}
Get-ChildItem Env:NOVA_AUTOMATION_MCP_* -ErrorAction SilentlyContinue | ForEach-Object {
    $savedMcpEnv[$_.Name] = $_.Value
}

Push-Location $root
try {
    if ($InstallDependencies) {
        Invoke-Checked 'npm.cmd' @('ci')
    }

    Invoke-Checked 'node' @(
        '--test',
        'extensions/nova-chrome/worker.test.mjs',
        'scripts/chrome-tools.test.mjs',
        'scripts/jianlai-tools.test.mjs'
    )
    Invoke-Checked 'node' @(
        '--test',
        '--test-name-pattern=browser|Jianlai|MCP',
        'scripts/automation-schema.test.mjs'
    )

    foreach ($name in $savedMcpEnv.Keys) {
        Remove-Item "Env:$name" -ErrorAction SilentlyContinue
    }

    foreach ($filter in @(
        'browser::',
        'jianlai',
        'lyra::turn::',
        'lyra::provider::',
        'lyra::tools::browser_governance_tests::',
        'lyra::prompt::',
        'lyra::context::',
        'automation_mcp',
        'tool_experience',
        'session_diagnostics',
        'visual_guard::tests'
    )) {
        Invoke-Checked 'cargo' @('test', '--manifest-path', 'src-tauri/Cargo.toml', '--lib', $filter)
    }

    Invoke-Checked 'cargo' @('check', '--manifest-path', 'src-tauri/Cargo.toml', '--tests')

    if ($FullBuild) {
        Invoke-Checked 'npm.cmd' @('run', 'check')
        Invoke-Checked 'npm.cmd' @('run', 'build')
        Invoke-Checked 'cargo' @('build', '--manifest-path', 'src-tauri/Cargo.toml', '--bin', 'nova')
    }

    Write-Host 'All automation checks passed.'
    Write-Host 'Real extension / multi-DPI / system-input desktop acceptance is still required before deployment.'
} finally {
    foreach ($name in $savedMcpEnv.Keys) {
        [Environment]::SetEnvironmentVariable($name, $savedMcpEnv[$name], 'Process')
    }
    Pop-Location
}
