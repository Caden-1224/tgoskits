# ESP32-P4 fast interactive image: UART0 IRQ receive/console acceptance.
param(
    [string]$Port = 'COM5',
    [ValidateRange(1, 300)][int]$BootTimeoutSeconds = 180
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.ReadTimeout = 5000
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

    $null = Wait-Line 'Serial console ready \(uart0-rx-irq\)' ($BootTimeoutSeconds * 1000)
    Send "help`n"
    $null = Wait-Line '^Live: watch' 10000
    $null = Wait-Line '^P4_BOOT_PHASE phase=first_help ' 10000

    Write-Host '> split echo across two writes'
    Send 'echo U'
    Start-Sleep -Milliseconds 20
    Send "ART`n"
    $null = Wait-Line '^OK echo=UART reply_us=\d+$' 10000

    Send "echo CRLF`r`n"
    $null = Wait-Line '^OK echo=CRLF reply_us=\d+$' 10000

    Send (('x' * 129) + "`n")
    $null = Wait-Line '^ERR LINE_TOO_LONG ' 10000
    Send "help`n"
    $null = Wait-Line '^Live: watch' 10000

    $exact = 'echo ' + ('x' * 123) + "`r`n"
    for ($i = 0; $i -lt 100; $i++) {
        Send $exact
        $null = Wait-Line '^OK echo=x{123} reply_us=\d+$' 10000
    }
    Write-Host 'P4_UART_IRQ_OK exact_lines=100 split=1 crlf=1 recover=1'
} finally {
    $serial.Dispose()
}
