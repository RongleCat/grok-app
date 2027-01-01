#requires -Version 5.1
[CmdletBinding(DefaultParameterSetName = 'Sample')]
param(
    [Parameter(Mandatory = $true, ParameterSetName = 'Sample')]
    [ValidateRange(1, 2147483647)] [int]$AppPid,
    [Parameter(ParameterSetName = 'Sample')]
    [ValidateRange(1, 3600)] [int]$DurationSeconds = 300,
    [Parameter(ParameterSetName = 'Sample')]
    [ValidateRange(1, 60)] [int]$IntervalSeconds = 5,
    [Parameter(Mandatory = $true, ParameterSetName = 'Mock')]
    [switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
$header = 'SampleUtc,Sample,Role,PID,ParentPID,PrivateBytes,FileVersion,StartUtc'
# The portable zip always names its desktop executable Grok.exe. Continue
# requiring an explicit PID, since the installed CLI may share that name.
$appNames = @('grok-app.exe', 'Grok App.exe', 'Grok.exe')
$appFilter = ($appNames | ForEach-Object { "Name = '$_'" }) -join ' OR '

function Get-WebViewRole([string]$Command, [bool]$DirectChild) {
    if ([string]::IsNullOrWhiteSpace($Command)) { return 'other' }
    if ($Command -match '(?:^|\s)"?--type(?:=|\s+)"?([a-z0-9_-]+)') {
        switch ($Matches[1]) {
            'renderer'    { return 'renderer' }
            'gpu-process' { return 'GPU' }
            'browser'     { return 'browser' }
            default       { return 'other' }
        }
    }
    if ($DirectChild) { return 'browser' }
    return 'other'
}

function Get-TreeRows($Root, $MockRows, $Clock) {
    # Query only immediate WebView2 children at each level. Never enumerate
    # command lines for the app, unrelated browsers or other applications.
    $parents = @{ ([int]$Root.ProcessId) = $Root.CreationDate }
    $seen = @{}
    $seen[[int]$Root.ProcessId] = $true
    [pscustomobject]@{
        Role = 'app'; ProcessId = $Root.ProcessId; Name = $Root.Name
        CreationDate = $Root.CreationDate; Bytes = $Root.Bytes
    }
    while ($parents.Count -gt 0 -and $Clock.Elapsed.TotalSeconds -lt $DurationSeconds) {
        if ($SelfTest) {
            $children = $MockRows
        } else {
            $ids = ($parents.Keys | ForEach-Object { "ParentProcessId = $_" }) -join ' OR '
            $children = Get-CimInstance -ClassName Win32_Process -OperationTimeoutSec 3 `
                -Filter "Name = 'msedgewebview2.exe' AND ($ids)" `
                -Property Name,ProcessId,ParentProcessId,CreationDate,CommandLine
        }
        $next = @{}
        foreach ($item in $children) {
            $id = [int]$item.ProcessId
            $parent = [int]$item.ParentProcessId
            if ($item.Name -ne 'msedgewebview2.exe' -or !$parents.ContainsKey($parent) -or
                $seen.ContainsKey($id) -or !$item.CreationDate -or
                $item.CreationDate -lt $parents[$parent]) { continue }
            $seen[$id] = $true
            $next[$id] = $item.CreationDate
            $role = Get-WebViewRole $item.CommandLine ($parent -eq $Root.ProcessId)
            [pscustomobject]@{
                Role = $role; ProcessId = $id; ParentProcessId = $parent; Name = $item.Name
                CreationDate = $item.CreationDate; Bytes = $item.Bytes
            }
        }
        $parents = $next
    }
}

function Write-Sample($Writer, $Rows, [int]$Index) {
    $utc = [datetime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', [cultureinfo]::InvariantCulture)
    foreach ($item in $Rows) {
        $id = [int]$item.ProcessId
        $parent = if ($item.Role -eq 'app') { '' } else { [int]$item.ParentProcessId }
        if ($SelfTest) {
            $bytes = [long]$item.Bytes
            $version = '1.2.3.4'
        } else {
            $proc = $null
            $version = ''
            try {
                $proc = Get-Process -Id $id
                # WMI timestamps have microsecond precision. Skip exited or recycled PIDs.
                $delta = $proc.StartTime.ToUniversalTime().Ticks - $item.CreationDate.ToUniversalTime().Ticks
                if ([Math]::Abs($delta) -gt 10000 -or ($proc.ProcessName + '.exe') -ne $item.Name) {
                    continue
                }
                $bytes = [long]$proc.PrivateMemorySize64
                try {
                    $v = $proc.MainModule.FileVersionInfo
                    if ($v) {
                        $version = @($v.FileMajorPart, $v.FileMinorPart, $v.FileBuildPart, $v.FilePrivatePart) -join '.'
                    }
                } catch { $version = '' }
            } catch { continue }
            finally { if ($proc) { $proc.Dispose() } }
        }
        # Fixed fields only. No paths, commands, titles, accounts or arbitrary text.
        $started = $item.CreationDate.ToUniversalTime().ToString('o', [cultureinfo]::InvariantCulture)
        $Writer.WriteLine((@($utc, $Index, $item.Role, $id, $parent, $bytes, $version, $started) -join ','))
    }
    $Writer.Flush()
}

function Open-Report([string]$File) {
    $stream = [IO.File]::Open($File, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    try { return [IO.StreamWriter]::new($stream, [Text.UTF8Encoding]::new($true)) }
    catch { $stream.Dispose(); throw }
}

function Test-Mock {
    $created = [datetime]::UtcNow
    $root = [pscustomobject]@{ ProcessId = 10; CreationDate = $created; Bytes = 4294967297 }
    $items = @(
        @(20,10,'mock-private-path --embedded-browser-webview=1'),
        @(21,20,'mock-private-path --type=renderer'),
        @(22,20,'mock-private-path --type=gpu-process'),
        @(23,20,'mock-private-path --type=utility'),
        @(24,20,$null),
        @(25,99,'mock-private-path --type=renderer'),
        @(26,10,'mock-private-path --type=renderer'),
        @(27,20,'mock-private-path --type=renderer')
    ) | ForEach-Object {
        [pscustomobject]@{
            ProcessId = $_[0]; ParentProcessId = $_[1]; CommandLine = $_[2]; Bytes = 4096
            Name = if ($_[0] -eq 26) { 'unrelated.exe' } else { 'msedgewebview2.exe' }
            CreationDate = if ($_[0] -eq 27) { $created.AddSeconds(-1) } else { $created }
        }
    }
    $buffer = [IO.StringWriter]::new()
    $buffer.WriteLine($header)
    $rows = @(Get-TreeRows $root $items ([Diagnostics.Stopwatch]::StartNew()))
    Write-Sample $buffer $rows 1
    $text = $buffer.ToString()
    $buffer.Dispose()
    $result = @($text | ConvertFrom-Csv)
    if (($result.Role -join ',') -ne 'app,browser,renderer,GPU,other,other' -or
        ($result.PID -join ',') -ne '10,20,21,22,23,24' -or
        $result[0].PrivateBytes -ne '4294967297' -or $text -match 'mock-private|--type' -or
        $result[1].StartUtc -ne $created.ToString('o') -or !$appFilter.Contains("Name = 'Grok.exe'")) {
        throw 'Mock sampling checks failed.'
    }
    Write-Output 'PASS mock: roles, ancestry, recycled PID, missing command, 64-bit bytes, CSV fields.'
}

if ($SelfTest) { Test-Mock; return }
if ($env:OS -ne 'Windows_NT') { throw 'Windows is required for live sampling.' }

$clock = [Diagnostics.Stopwatch]::StartNew()
$index = 0
$writer = $null
$created = $null
try {
    while ($clock.Elapsed.TotalSeconds -lt $DurationSeconds) {
        $root = Get-CimInstance -ClassName Win32_Process -OperationTimeoutSec 3 `
            -Filter "ProcessId = $AppPid AND ($appFilter)" `
            -Property Name,ProcessId,CreationDate
        if (!$root -or !$root.CreationDate -or ($created -and $created -ne $root.CreationDate)) {
            Write-Warning 'Target not found, exited or replaced. Sampling stopped.'
            break
        }
        if (!$writer) {
            $created = $root.CreationDate
            $name = 'grok-wv2-' + [datetime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N') + '.csv'
            $writer = Open-Report (Join-Path $PSScriptRoot $name)
            $writer.WriteLine($header)
            Write-Output "Local CSV: $name"
        }
        $rows = @(Get-TreeRows $root $null $clock)
        $index++
        Write-Sample $writer $rows $index
        $delay = [Math]::Min([double]$IntervalSeconds, $DurationSeconds - $clock.Elapsed.TotalSeconds)
        if ($delay -gt 0) { Start-Sleep -Milliseconds ([int]($delay * 1000)) }
    }
    Write-Output "Samples: $index"
} catch {
    Write-Warning 'Sampling stopped. Check PID, local process access and output folder permissions.'
    exit 1
} finally {
    if ($writer) { $writer.Dispose() }
}
