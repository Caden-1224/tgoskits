# ESP32-P4 default dual-core cumulative image: overflow is observable, partial line is discarded, next command recovers.
param([string]$Port = 'COM5')
$ErrorActionPreference = 'Stop'
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.ReadTimeout = 5000
$serial.WriteTimeout = 5000
$serial.Encoding = [Text.Encoding]::UTF8
function Read-Line { $line = $serial.ReadLine().TrimEnd("`r"); Write-Host $line; return $line }
function Wait-Line([string]$Pattern, [int]$TimeoutMs = 15000) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.ElapsedMilliseconds -lt $TimeoutMs) {
        $serial.ReadTimeout = [Math]::Max(1, $TimeoutMs - $clock.ElapsedMilliseconds)
        try { $line = Read-Line } catch [TimeoutException] { break }
        if ($line -match $Pattern) { return $line }
    }
    throw "Missing line: $Pattern"
}
try {
    $serial.Open()
    $serial.DtrEnable = $false
    $serial.RtsEnable = $true
    Start-Sleep -Milliseconds 100
    $serial.DiscardInBuffer()
    $serial.RtsEnable = $false
    $null = Wait-Line 'Serial console ready \(uart0-rx-irq\)' 180000
    $burst = [Text.Encoding]::ASCII.GetBytes(('y' * 4096) + "`n")
    Write-Host '> 4096-byte burst without reading'
    $serial.Write($burst, 0, $burst.Length)
    $null = Wait-Line 'P4_UART_RX_OVERFLOW discarded_partial_line' 15000
    Start-Sleep -Milliseconds 5000
    Write-Host '> resync newline after overflow'
    $nl = [Text.Encoding]::ASCII.GetBytes("`n")
    $serial.Write($nl, 0, $nl.Length)
    Start-Sleep -Milliseconds 5000
    Write-Host '> help after overflow'
    $help = [Text.Encoding]::UTF8.GetBytes("help`n")
    $serial.Write($help, 0, $help.Length)
    $null = Wait-Line '^Live: watch' 10000
    Write-Host 'P4_UART_OVERFLOW_RECOVERY_OK'
} finally { $serial.Dispose() }
