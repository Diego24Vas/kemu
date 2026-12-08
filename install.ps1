# Ejecuta en PowerShell desde la raíz del repositorio.
param([switch]$Plan)

$ErrorActionPreference = 'Stop'

function Invoke-Checked {
    param([string]$Program, [string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program termino con codigo $LASTEXITCODE."
    }
}

function Install-WithWinget {
    param([string]$Id, [string[]]$Options = @())
    Write-Host "Instalando $Id con WinGet"
    Invoke-Checked winget (@('install', '--exact', '--id', $Id, '--source', 'winget',
        '--accept-source-agreements') + $Options)
}

function Test-Qemu {
    (Get-Command qemu-system-x86_64.exe -CommandType Application -ErrorAction SilentlyContinue) -and
        (Get-Command qemu-img.exe -CommandType Application -ErrorAction SilentlyContinue)
}

Write-Host 'Instalador de Kemu para Windows x64'
Write-Host 'Si faltan, instalara QEMU, Rust estable y Visual Studio Build Tools con C++.'
Write-Host 'Cargo compilara Kemu y lo instalara para tu usuario.'
if ($Plan) { return }

if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'Kemu requiere Windows de 64 bits.'
}
if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
    throw 'Instala o actualiza App Installer (WinGet) desde Microsoft Store y vuelve a ejecutar el script.'
}

$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$installRoot = if ($env:CARGO_INSTALL_ROOT) { $env:CARGO_INSTALL_ROOT } else { $cargoHome }
$cargoBin = Join-Path $cargoHome 'bin'
$kemuBin = Join-Path $installRoot 'bin'
$qemuBin = Join-Path $env:ProgramFiles 'qemu'
$env:Path = "$cargoBin;$env:Path"

if (-not (Test-Qemu)) {
    $env:Path += ";$qemuBin"
    if (-not (Test-Qemu)) {
        Install-WithWinget 'SoftwareFreedomConservancy.QEMU'
    }
    if (-not (Test-Qemu)) {
        throw 'Agrega al PATH la carpeta con qemu-system-x86_64.exe y qemu-img.exe y vuelve a ejecutar el instalador.'
    }
}

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$vcTools = if (Test-Path $vswhere) {
    & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
if (-not $vcTools) {
    Install-WithWinget 'Microsoft.VisualStudio.2022.BuildTools' @(
        '--override', '--passive --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
    )
}

$rustVersion = if (Get-Command rustc -ErrorAction SilentlyContinue) { & rustc --version }
$hasRust = $rustVersion -match '^rustc ([0-9]+\.[0-9]+\.[0-9]+)' -and
    [version]$Matches[1] -ge [version]'1.89.0' -and (Get-Command cargo -ErrorAction SilentlyContinue)
$cargoProgram = 'cargo'
$cargoArgs = @()
if (-not $hasRust) {
    if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
        Install-WithWinget 'Rustlang.Rustup'
    }
    Invoke-Checked rustup @('toolchain', 'install', 'stable-x86_64-pc-windows-msvc', '--profile', 'minimal')
    $cargoProgram = 'rustup'
    $cargoArgs = @('run', 'stable-x86_64-pc-windows-msvc', 'cargo')
}

Invoke-Checked qemu-system-x86_64.exe @('--version')
Invoke-Checked qemu-img.exe @('--version')
Invoke-Checked $cargoProgram ($cargoArgs + @('install', '--path', $PSScriptRoot, '--locked', '--root', $installRoot))

# Conserva el PATH existente y agrega las rutas que usa esta instalación.
$qemuCommand = Get-Command qemu-system-x86_64.exe -CommandType Application | Select-Object -First 1
$imgCommand = Get-Command qemu-img.exe -CommandType Application | Select-Object -First 1
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$pathEntries = @($userPath -split ';' | Where-Object { $_ })
$installPaths = @($kemuBin, (Split-Path $qemuCommand.Source), (Split-Path $imgCommand.Source))
foreach ($path in $installPaths) {
    if ($pathEntries -notcontains $path) { $pathEntries += $path }
}
[Environment]::SetEnvironmentVariable('Path', ($pathEntries -join ';'), 'User')
$env:Path = "$kemuBin;$env:Path"

Write-Host 'Instalacion completa. Ejecuta kemu o abre una nueva terminal.'
Write-Host 'Para ver los iconos, consulta la seccion de fuentes del README.'
