# Brings the Grafeno service's database on Windows up to the current
# storage formats (docs/storage-migration.md): plans the migration, stops
# the service, backs the file up and migrates it (`grafeno storage apply`),
# and starts the service again, whatever happened. Run it as administrator:
#
#   packaging\scripts\storage-upgrade.ps1 [-Yes] [-Options "--encoding","compressed",...]
#
# Without -Options it runs:
#   --encoding compressed --reindex-existing --fulltext postings
#   --vector-links numbers --verify --compact
# A migration that stops halfway leaves a valid file: `grafeno storage
# resume --config ...` runs it to its end. The file as it was is kept
# beside it as <file>.before-<id>.redb.
param(
    [switch]$Yes,
    [string[]]$Options = @(
        "--encoding", "compressed", "--reindex-existing", "--fulltext", "postings",
        "--vector-links", "numbers", "--verify", "--compact"
    ),
    [string]$Service = "Grafeno",
    [string]$Config = (Join-Path $env:ProgramData "Grafeno\grafeno.toml")
)
$ErrorActionPreference = "Stop"

if (-not (Test-Path $Config)) { throw "no settings at $Config" }
# The service's own executable, so the migration runs the same release.
$image = (Get-CimInstance Win32_Service -Filter "Name='$Service'").PathName
if ($image -match '^"([^"]+)"') { $exe = $Matches[1] }
elseif ($image) { $exe = ($image -split ' ')[0] }
else { $exe = (Get-Command grafeno -ErrorAction Stop).Source }

Write-Host "== The file now"
& $exe storage status --config $Config
Write-Host ""
Write-Host "== The plan: grafeno storage apply $($Options -join ' ')"
& $exe storage plan --config $Config @Options
if ($LASTEXITCODE -ne 0) { throw "the plan failed" }
Write-Host ""
if (-not $Yes) {
    $answer = Read-Host "Stop the $Service service and migrate? [y/N]"
    if ($answer -notin @("y", "Y", "yes")) { Write-Host "Nothing changed."; exit 0 }
}

$running = (Get-Service $Service -ErrorAction SilentlyContinue).Status -eq "Running"
if ($running) { Stop-Service $Service }
try {
    & $exe storage apply --config $Config @Options
    $status = $LASTEXITCODE
} finally {
    if ($running) { Start-Service $Service }
}
if ($status -ne 0) {
    Write-Host "The migration stopped (exit $status). The file is valid; run"
    Write-Host "  grafeno storage resume --config `"$Config`""
    Write-Host "with the service stopped to finish it, or restore the copy it names above."
    exit $status
}
Write-Host "Done."
