# UDF cross-check on a Windows GitHub Actions runner (see .github/workflows/oracle-udf.yml).
# Windows formats a VHD with UDF of every revision it writes (diskpart), fills it with files
# (udf_tree.py populate), and s0 must extract exactly what Windows shows when the VHD is
# attached read-only.
#
#   pwsh .github/oracle/udf_windows.ps1 path\to\s0.exe [work dir]
param([string]$S0, [string]$W = "$env:RUNNER_TEMP\udf-oracle")

$ErrorActionPreference = 'Continue'
$S0 = (Resolve-Path $S0).Path
$Tree = Join-Path $PSScriptRoot 'udf_tree.py'
Remove-Item -Recurse -Force $W -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force "$W\out", "$W\samples" | Out-Null
Set-Location $W

$script:pass = 0
$script:fail = 0
function Ok($m) { Write-Output "ok   $m"; $script:pass++ }
function Bad($m) { Write-Output "FAIL $m"; $script:fail++ }

function Invoke-Diskpart([string]$name, [string[]]$lines) {
    $file = "$W\out\$name.diskpart"
    $lines | Set-Content -Encoding ascii $file
    $log = diskpart /s $file 2>&1 | Out-String
    $log | Set-Content -Encoding utf8 "$W\out\$name.diskpart.log"
    return $log
}

function Test-Revision([string]$rev, [string]$extra = '', [switch]$Fragment, [switch]$Sample) {
    $name = "win-" + $rev.Replace('.', '') + $(if ($extra) { '-dup' } elseif ($Sample) { '-sample' } else { '' })
    $size = $(if ($Sample) { 16 } else { 96 })
    $vhd = "$W\$name.vhd"
    $log = Invoke-Diskpart "$name-make" @(
        "create vdisk file=`"$vhd`" maximum=$size type=fixed",
        "select vdisk file=`"$vhd`"",
        'attach vdisk',
        'create partition primary',
        "format fs=udf revision=$rev label=`"SZ $rev`" quick $extra",
        'assign letter=U',
        'exit')
    if (-not (Test-Path 'U:\')) {
        Bad "${name}: diskpart could not format it: $(($log -split "`n" | Where-Object { $_.Trim() } | Select-Object -Last 2) -join ' ')"
        Invoke-Diskpart "$name-drop" @("select vdisk file=`"$vhd`"", 'detach vdisk', 'exit') | Out-Null
        return
    }
    if ($Sample) { python $Tree populate 'U:\' --no-links --small } else { python $Tree populate 'U:\' --no-links }
    if ($Fragment) { python $Tree fragment 'U:\' 300 }
    Invoke-Diskpart "$name-detach" @("select vdisk file=`"$vhd`"", 'detach vdisk', 'exit') | Out-Null
    Invoke-Diskpart "$name-ro" @(
        "select vdisk file=`"$vhd`"",
        'attach vdisk readonly',
        'select partition 1',
        'assign letter=U',
        'exit') | Out-Null
    $info = & $S0 info $vhd 2>&1 | Out-String
    $info | Set-Content -Encoding utf8 "$W\out\$name.info"
    $x = "$W\x-$name"
    $ext = & $S0 extract $vhd -o $x 2>&1 | Out-String
    $ext | Set-Content -Encoding utf8 "$W\out\$name.extract"
    if ($LASTEXITCODE -ne 0) {
        Bad "${name}: s0 extract: $(($ext -split "`n" | Where-Object { $_.Trim() } | Select-Object -Last 1))"
    } else {
        $diff = python $Tree compare 'U:\' $x 2>&1 | Out-String
        $rc = $LASTEXITCODE
        $diff | Set-Content -Encoding utf8 "$W\out\$name.diff"
        $fsline = ($info -split "`n" | Where-Object { $_ -match 'file system' } | Select-Object -First 1) -replace '\s+', ' '
        $last = ($diff -split "`n" | Where-Object { $_.Trim() } | Select-Object -Last 1)
        if ($Sample) { python $Tree manifest 'U:\' "$W\samples\$name.json" }
        if ($rc -eq 0) { Ok "${name}: $fsline : $last" }
        else { Bad "${name}: $((($diff -split "`n") | Select-Object -First 4) -join ' ')" }
    }
    Remove-Item -Recurse -Force $x -ErrorAction SilentlyContinue
    Invoke-Diskpart "$name-drop" @("select vdisk file=`"$vhd`"", 'detach vdisk', 'exit') | Out-Null
    if ($Sample) {
        python -c "import gzip,sys; open(sys.argv[2],'wb').write(gzip.compress(open(sys.argv[1],'rb').read(),9))" $vhd "$W\samples\$name.vhd.gz"
    } else {
        Remove-Item -Force $vhd -ErrorAction SilentlyContinue
    }
}

[System.Environment]::OSVersion.VersionString
foreach ($rev in '1.02', '1.50', '2.00', '2.01', '2.50', '2.60') { Test-Revision $rev }
Test-Revision '2.50' 'duplicate'
Test-Revision '2.01' -Fragment

# A small sample for the test suite: Windows' UDF 2.50 (a metadata partition), compressed.
Test-Revision '2.50' -Sample

Write-Output ''
Write-Output "$script:pass passed, $script:fail failed"
if ($script:fail -ne 0) { exit 1 }
