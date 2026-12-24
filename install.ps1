# For building FLEX MCP from its source: installs FFmpeg with winget, builds the server, and starts its setup.
# Run it in this folder:  powershell -ExecutionPolicy Bypass -File install.ps1
# With the finished program, a double-click on it does the same without this script.
$ErrorActionPreference = 'Stop'
function Find-Program($name) { Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1 }

Write-Host '1/4 winget'
# Only capture_video needs winget and FFmpeg, so a failure in these two steps does not stop the rest.
try {
    if (-not (Find-Program winget)) {
        $env:PATH += ";$env:LOCALAPPDATA\Microsoft\WindowsApps"
        # Windows usually has it already, but not yet set up for this user.
        try { Add-AppxPackage -RegisterByFamilyName -MainPackage Microsoft.DesktopAppInstaller_8wekyb3d8bbwe } catch { }
    }
    if (-not (Find-Program winget)) {
        Write-Host '    Downloading it from Microsoft...'
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        Install-PackageProvider -Name NuGet -MinimumVersion 2.8.5.201 -Scope CurrentUser -Force | Out-Null
        Install-Module Microsoft.WinGet.Client -Repository PSGallery -Scope CurrentUser -Force
        Repair-WinGetPackageManager
    }
    $winget = Find-Program winget
    if (-not $winget) { throw 'winget is still missing. Install "App Installer" from the Microsoft Store.' }

    Write-Host '2/4 FFmpeg (accepts the terms of winget and of the package)'
    & $winget.Source install --id Gyan.FFmpeg --exact --source winget --accept-package-agreements --accept-source-agreements --disable-interactivity
    # -1978335189: already there and up to date.
    if ($LASTEXITCODE -notin 0, -1978335189) { throw "winget could not install FFmpeg (code $LASTEXITCODE)." }
} catch { Write-Warning "$_ Everything except capture_video works without FFmpeg; run this script again to retry." }

Write-Host '3/4 Server'
$built = Join-Path $PSScriptRoot 'target\release\robloxstudio-mcp.exe'
$cargo = Find-Program cargo
if (-not $cargo) { $cargo = Find-Program (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe') }
if ($cargo -and (Test-Path (Join-Path $PSScriptRoot 'Cargo.toml'))) {
    Push-Location $PSScriptRoot
    try { & $cargo.Source build --release --bins } finally { Pop-Location }
    if ($LASTEXITCODE -ne 0) { throw 'The server could not be built; see the messages above. Nothing was changed.' }
} elseif (-not (Test-Path $built)) { throw 'There is no built server. Download FLEX-MCP-Setup.exe from the Releases page, or install Rust from https://rustup.rs and run this script again.' }

Write-Host '4/4 Setup'
& $built --setup
exit $LASTEXITCODE
