# Windows Release test binaries, produced with cargo test --release --bin gitui --no-run.
param(
    [Parameter(Mandatory)][string]$Before,
    [Parameter(Mandatory)][string]$After,
    [string]$Previous,
    [Parameter(Mandatory)][string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'
$executables = @{ base = (Resolve-Path $Before).Path; after = (Resolve-Path $After).Path }
$directory = New-Item -ItemType Directory -Path $OutputDirectory
$order = 'base-A','after-A','after-B','base-B','after-C','base-C','base-D','after-D','syntax'
if ($Previous) {
    $executables.prior = (Resolve-Path $Previous).Path
    $order = 'base-A','prior-A','after-A','prior-B','after-B','base-B',
             'after-C','base-C','prior-C','after-D','prior-D','base-D',
             'base-E','after-E','prior-E','prior-F','base-F','after-F','syntax'
}
foreach ($run in $order) {
    $variant = $run.Split('-')[0]
    $test = 'compare_diff'
    if ($run -eq 'syntax') {
        $variant = 'after'
        $test = 'viewport_syntax'
    }
    $out = Join-Path $directory.FullName "$run.out"
    $err = Join-Path $directory.FullName "$run.err"
    $process = Start-Process -FilePath $executables[$variant] -WindowStyle Hidden -PassThru -RedirectStandardOutput $out -RedirectStandardError $err -ArgumentList @(
        "components::diff::bench::$test",'--ignored','--exact','--nocapture','--test-threads=1'
    )
    $peak = 0L
    while (!$process.HasExited) {
        $process.Refresh()
        $peak = [Math]::Max($peak, $process.PeakWorkingSet64)
        Start-Sleep -Milliseconds 15
    }
    $process.WaitForExit()
    $expected = if ($run -eq 'syntax') {101} else {312}
    $samples = Select-String -Path $out -Pattern 'SBS (\S+) (\d+) (\d+)'
    if ($process.ExitCode -ne 0 -or $samples.Count -ne $expected) {
        throw "Check $err and $out"
    }
    "PeakWorkingSet $peak" | Add-Content $out
    Write-Host "$run $peak"
    $records = foreach ($sample in $samples) {
        $groups = $sample.Matches[0].Groups
        [pscustomobject]@{
            run = $run
            operation = $groups[1].Value
            sample = $groups[2].Value
            nanoseconds = $groups[3].Value
            process_peak_bytes = $peak
        }
    }
    $records | Export-Csv (Join-Path $directory.FullName 'samples.csv') -Append -NoTypeInformation -Encoding ascii -WarningAction SilentlyContinue
}
