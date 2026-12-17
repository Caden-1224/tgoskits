# ESP32-P4 default cumulative image: interactive console commands on COM5.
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
    $null = Wait-Line 'Serial console ready \(uart0-rx-irq\)' 180000
    Send "help`n"
    $null = Wait-Line '^OK commands=help,echo_' 10000
    $null = Wait-Line '^Live: watch \[1\.\.10\] \| timer <1\.\.60 seconds> \| stop$' 10000
    Send "status`n"
    $null = Wait-Line '^Boot checks: scheduler PASS, timers PASS, FreeRTOS demo PASS\.$' 5000
    Send "watch 2`n"
    $null = Wait-Line '^Watching 2 new messages\.' 5000
    $null = Wait-Line '^Watch complete\.' 10000
    Send "timer 2`n"
    $null = Wait-Line '^\[Timer\] 2s countdown started\.' 5000
    $null = Wait-Line '^\[Timer\] TIME UP!' 6000
    Send "timer 10`n"
    $null = Wait-Line '^\[Timer\] 10s countdown started\.' 5000
    Send "stop`n"
    $null = Wait-Line '^\[Timer\] Cancelled\.$' 5000
    Send "watch 10`n"
    $null = Wait-Line '^Watching 10 new messages\.' 5000
    Send "stop`n"
    $null = Wait-Line '^Watch off\. FreeRTOS tasks still running\.$' 5000
    Send "status`n"
    $null = Wait-Line '^Boot checks: scheduler PASS, timers PASS, FreeRTOS demo PASS\.$' 5000
    Write-Host '> split echo across >1s idle wait boundary'
    Send 'echo sleep'
    Start-Sleep -Milliseconds 1100
    Send "boundary`n"
    $null = Wait-Line '^OK echo=sleepboundary reply_us=\d+$' 5000
    Write-Host 'P4_UART_LIVE_OK help=1 status=1 watch=2 timer=2 stop=timer+watch split_sleep_boundary=1'
} finally {
    $serial.Dispose()
}
