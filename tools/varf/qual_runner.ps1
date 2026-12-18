# VartaDB Portable Qualification Runner (Stream F — Native Windows & WSL2 PowerShell)
param(
    [string]$Profile = "smoke",
    [string]$OutDir = "artifacts/portable_qual"
)

$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$Sha = (git rev-parse HEAD 2>$null)
$Branch = (git rev-parse --abbrev-ref HEAD 2>$null)
$RustcVer = (rustc --version 2>$null)
$Drive = Get-PSDrive -Name ($PWD.Drive.Name)
$FreeBytes = $Drive.Free

$Preflight = @(
    "timestamp_utc=$((Get-Date).ToUniversalTime().ToString('o'))",
    "os=Windows arch=$env:PROCESSOR_ARCHITECTURE",
    "branch=$Branch sha=$Sha",
    "rustc=$RustcVer",
    "free_bytes=$FreeBytes",
    "profile=$Profile"
)
$Preflight | Set-Content -Path "$OutDir/preflight.txt"

if ($FreeBytes -lt 536870912) {
    Write-Error "Less than 512 MiB free disk ($FreeBytes bytes)"
    exit 2
}

$LogFile = "$OutDir/$Profile.log"
$Status = "PASS"
try {
    switch ($Profile) {
        "smoke" { cargo test -p varta-engine-adapter -p vartalab -p varta-observability-proto *>&1 | Tee-Object -FilePath $LogFile }
        "wave4-protos" { cargo test -p varta-engine-adapter -p vartalab -p varta-observability-proto -p varta-opt-proto -p varta-pgwire-proto -p varta-mysqlwire-proto -p varta-cache-proto -p varta-migrate *>&1 | Tee-Object -FilePath $LogFile }
        "m16a-consensus" { cargo test -p varta-consensus --all-features --tests *>&1 | Tee-Object -FilePath $LogFile }
        "governance" { python scripts/validate_governance.py --ci *>&1 | Tee-Object -FilePath $LogFile }
        default { throw "Unknown profile: $Profile" }
    }
    if ($LASTEXITCODE -ne 0) { $Status = "FAIL" }
} catch {
    $Status = "FAIL"
}

$Hash = (Get-FileHash -Algorithm SHA256 -Path $LogFile).Hash.ToLower()
@{
    schema_version = 1
    profile = $Profile
    status = $Status
    os = "Windows"
    arch = $env:PROCESSOR_ARCHITECTURE
    branch = $Branch
    sha = $Sha
    rustc = $RustcVer
    free_bytes = $FreeBytes
    log_file = $LogFile
    log_sha256 = $Hash
} | ConvertTo-Json | Set-Content -Path "$OutDir/manifest.json"

Write-Host "PORTABLE_QUAL status=$Status sha256=$Hash"
if ($Status -ne "PASS") { exit 1 }
