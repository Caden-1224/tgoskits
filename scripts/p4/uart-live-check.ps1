param([string]$Port = 'COM5')
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.ReadTimeout = 500
$serial.WriteTimeout = 3000
$serial.Encoding = [Text.Encoding]::UTF8
function Read-Line {
    $line = $serial.ReadLine().TrimEnd("`r")
    Write-Host $line
    return $line
}
function Wait-Line([string]$Pattern, [int]$TimeoutMs = 10000) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.ElapsedMilliseconds -lt $TimeoutMs) {
        $serial.ReadTimeout = [Math]::Max(1, $TimeoutMs - $clock.ElapsedMilliseconds)
        try { $line = Read-Line } catch [TimeoutException] { break }
        if ($line -match $Pattern) { return $line }
    }
    throw "Missing line: $Pattern"
}
function Send([string]$Text) {
    Write-Host "> $($Text.TrimEnd())"
    $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
    $serial.Write($bytes, 0, $bytes.Length)
}
try {
    $serial.Open()
    $serial.DtrEnable = $false
    $serial.RtsEnable = $true
    Start-Sleep -Milliseconds 100
    $serial.DiscardInBuffer()
    $serial.RtsEnable = $false
    $null = Wait-Line 'Serial console ready \(uart0-rx-irq\)' 60000
    Send "watch 2`n"
    $null = Wait-Line '^Watching 2 new messages\.' 5000
    $null = Wait-Line '^Watch complete\.' 5000
    Send "timer 2`n"
    $null = Wait-Line '^\[Timer\] 2s countdown started\.' 5000
    $null = Wait-Line '^\[Timer\] TIME UP!' 6000
    Write-Host '> split echo across >1s idle wait boundary'
    Send 'echo sleep'
    Start-Sleep -Milliseconds 1100
    Send "boundary`n"
    $null = Wait-Line '^OK echo=sleepboundary reply_us=\d+$' 5000
    Write-Host 'P4_UART_LIVE_OK watch=2 timer=2 split_sleep_boundary=1'
} finally {
    $serial.Dispose()
}
