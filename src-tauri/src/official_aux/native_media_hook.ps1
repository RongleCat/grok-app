# Managed by Grok App. Grok starts this script with PowerShell -File on Windows.
$ErrorActionPreference = 'Stop'
try {
    # One JSON object per invocation. A launcher can keep its pipe open even
    # after sending a complete event. Never wait for EOF or a trailing newline.
    $stdin = [Console]::OpenStandardInput()
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $bytes = [byte[]]::new(8192)
    $body = [IO.MemoryStream]::new()
    while ($true) {
        $remaining = 500 - [int]$clock.ElapsedMilliseconds
        if ($remaining -le 0) { exit 0 }
        $read = $stdin.ReadAsync($bytes, 0, $bytes.Length)
        if (!$read.Wait($remaining) -or !$read.Result) { exit 0 }
        $body.Write($bytes, 0, $read.Result)
        if ($body.Length -gt 1MB) { exit 0 }
        $json = [Text.Encoding]::UTF8.GetString($body.GetBuffer(), 0, $body.Length)
        if (!$json.TrimEnd().EndsWith('}')) { continue }
        try { $eventData = ConvertFrom-Json -InputObject $json } catch { continue }
        break
    }
    $reason = $null
    $tool = $eventData.toolName
    if (!$tool) { $tool = $eventData.tool_name }
    if ($tool -match '^(image_gen|image_edit|image_to_video|reference_to_video)$') {
        $reason = '__IMAGINE_REASON__'
    } elseif ($tool -match '^(read_file|read|notebookread|hashline_read)$') {
        $argsData = $eventData.toolInput
        if (!$argsData) { $argsData = $eventData.tool_input }
        foreach ($key in 'target_file','path','file_path','filePath','paths') {
            if ($argsData.$key -match '\.(png|jpe?g|gif|webp|bmp|heic|avif|svg)\s*$') {
                $reason = '__READ_REASON__'
                break
            }
        }
    }
    if ($reason) {
        [Console]::Out.WriteLine((@{decision='deny';reason=$reason} | ConvertTo-Json -Compress))
    }
} catch {
    # No decision on empty or malformed input. Never grant permissions here.
}
exit 0
