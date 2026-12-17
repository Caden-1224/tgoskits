# ESP32-P4 Windows 串口验收。关闭其他 COM 端口占用者后执行。
param(
    [string]$Port = 'COM5',
    [ValidateRange(1, 300)][int]$BootTimeoutSeconds = 180,
    [ValidateRange(1, 8000)][int]$MaxBoundaryRequests = 2500,
    [switch]$ExactCount
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.ReadTimeout = 5000
$serial.WriteTimeout = 3000
$serial.Encoding = [Text.Encoding]::UTF8
$script:requestWindow = $null

function Read-Line {
    $line = $serial.ReadLine().TrimEnd("`r")
    Write-Host $line
    if ($line -match '^UART_SCHED mode=requests ') { $script:requestWindow = $line }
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

function Exchange([byte[]]$Bytes, [string]$Expected) {
    # 一次 write 整行发送，不模拟逐字敲入。
    $serial.Write($Bytes, 0, $Bytes.Length)
    $reply = Wait-Line '^(OK |ERR )'
    if ($reply -notmatch $Expected) { throw "Expected $Expected; got $reply" }
}

function Send([string]$Text, [string]$Expected) {
    Write-Host "> $($Text.TrimEnd())"
    Exchange ([Text.Encoding]::UTF8.GetBytes($Text)) $Expected
}

try {
    $serial.Open()
    $serial.DtrEnable = $false
    $serial.RtsEnable = $true
    Start-Sleep -Milliseconds 100
    $serial.DiscardInBuffer()
    $serial.RtsEnable = $false

    $null = Wait-Line '^P4_UART_READY ' ($BootTimeoutSeconds * 1000)
    $idle = Wait-Line '^UART_SCHED mode=idle '
    if ($script:requestWindow) { throw 'Request samples appeared before sending anything' }

    Send "help`n" '^OK commands=help,echo_'
    Send "echo UART`r`n" '^OK echo=UART reply_us=\d+$'
    Send "echo   `n" '^ERR EMPTY_ECHO '
    Send "`n" '^ERR EMPTY_COMMAND '
    Send "ls`n" '^ERR UNKNOWN_COMMAND '
    Write-Host '> invalid UTF-8: 65 63 68 6f 20 ff 0a'
    Exchange ([byte[]](101,99,104,111,32,255,10)) '^ERR INVALID_UTF8 '
    Send "help`n" '^OK commands='
    Write-Host '> 129 bytes plus LF in one write, then help'
    Exchange ([Text.Encoding]::ASCII.GetBytes(('x' * 129) + "`n")) '^ERR LINE_TOO_LONG '
    Send "help`r`n" '^OK commands='

    $exact = 'echo ' + ('x' * 123) + "`r`n"
    Write-Host '> repeated exact 128-byte echo lines with CRLF'
    $requests = 0
    do {
        Exchange ([Text.Encoding]::UTF8.GetBytes($exact)) '^OK echo=x{123} reply_us=\d+$'
        $requests++
    } while ($requests -lt $MaxBoundaryRequests -and ($ExactCount -or -not $script:requestWindow))

    if (-not $script:requestWindow) { $null = Wait-Line '^UART_SCHED mode=requests ' }
    foreach ($window in @($idle, $script:requestWindow)) {
        if ($window -notmatch 'period_ms=10 threshold_us=15000 samples=100 max_us=(\d+) overruns=0$' -or [int]$Matches[1] -gt 15000) {
            throw "Scheduling gate failed: $window"
        }
    }
    Write-Host "P4_UART_OK exact_boundary_requests=$requests"
} finally {
    $serial.Dispose()
}
