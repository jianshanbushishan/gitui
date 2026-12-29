# Run the three production builds in all six orders in independent Windows consoles.
param(
    [Parameter(Mandatory)][string]$Before,
    [Parameter(Mandatory)][string]$Previous,
    [Parameter(Mandatory)][string]$After,
    [Parameter(Mandatory)][string]$Repo,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [int]$Cycles = 4,
    [int]$Arrows = 5
)
$ErrorActionPreference = 'Stop'
$executables = @{ base = $Before; prior = $Previous; after = $After }
$dir = New-Item -ItemType Directory -Path $OutputDirectory
$round = 0
foreach ($order in 'base prior after','prior after base','after base prior','after prior base','base after prior','prior base after') {
    $round++
    foreach ($name in $order.Split(' ')) {
        $label = "$name-$round"
        $csv = Join-Path $dir.FullName "$label.csv"
        python "$PSScriptRoot/console.py" --exe $executables[$name] --repo $Repo --csv $csv --label $label --cycles $Cycles --arrows $Arrows
        if ($LASTEXITCODE -ne 0) { throw "Failed at $label" }
        $samples = Import-Csv $csv
        if ($samples.Count -ne 1 + $Cycles * (8 + 2 * $Arrows)) { throw "Incomplete run $label" }
        $samples | Export-Csv (Join-Path $dir.FullName "terminal.csv") -Append -NoTypeInformation -Encoding ascii -WarningAction SilentlyContinue
        Write-Host "$label $($samples.Count)"
    }
}
