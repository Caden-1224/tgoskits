# ESP32-P4 Windows 串口验收。关闭其他 COM 端口占用者后执行。
param(
    [string]$Port = 'COM5',
    [ValidateRange(1, 300)][int]$BootTimeoutSeconds = 10,
    [ValidateRange(1, 8000)][int]$MaxBoundaryRequests = 400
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
    $reply = Wait-Line '^(OK |ERR |unknown |NO_DATA )'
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

    $snapshot = Wait-Line '^SCHED_WAKE ' ($BootTimeoutSeconds * 1000)
    if ($snapshot -notmatch 'busy_samples=(\d+) busy_max_us=(\d+) busy_overruns=(\d+) preempted_during_inference=(\d+)$') {
        throw "Missing scheduler snapshot: $snapshot"
    }
    $samples, $maxUs, $overruns, $preemptions = $Matches[1], $Matches[2], $Matches[3], $Matches[4]
    $pass = Wait-Line '^P4_MODEL_(OK|FAILED)'
    $null = Wait-Line '^P4_UART_READY '
    $idle = Wait-Line '^UART_SCHED mode=idle '
    if ($script:requestWindow) { throw 'Request samples appeared before sending anything' }

    $wake = '任务醒来比计划最迟晚了多长时间'
    $preempt = '跑模型的中途有高优先级任务抢了处理器吗'
    $other = '能帮我订明天的电影票吗'
    $wakeExpected = "^OK intent=wake scores=363,-182,-179 samples=$samples max_us=$maxUs overruns=$overruns reply_us=\d+$"
    $preemptExpected = "^OK intent=preempt scores=-92,287,-194 samples=$samples preempted_during_inference=$preemptions reply_us=\d+$"
    Send "help`n" '^OK commands=help,probe_'
    Send "probe $wake`n" $wakeExpected
    Send "probe $preempt`r`n" $preemptExpected
    Send "probe $other`n" '^unknown scores=-77,-90,170 reply_us=\d+$'
    Send "probe   `n" '^ERR EMPTY_QUERY '
    Send "`n" '^ERR EMPTY_COMMAND '
    Send "ls`n" '^ERR UNKNOWN_COMMAND '
    Write-Host '> invalid UTF-8: 70 72 6f 62 65 20 ff 0a'
    Exchange ([byte[]](112,114,111,98,101,32,255,10)) '^ERR INVALID_UTF8 '
    Send "help`n" '^OK commands='
    Write-Host '> 129 bytes plus LF in one write, then help'
    Exchange ([Text.Encoding]::ASCII.GetBytes(('x' * 129) + "`n")) '^ERR LINE_TOO_LONG '
    Send "help`r`n" '^OK commands='

    # 128 字节边界，空格补足，不改变模型输入；每次等回复再发下一条。
    $valid = 'probe ' + $wake
    $exact = $valid + (' ' * (128 - [Text.Encoding]::UTF8.GetByteCount($valid))) + "`r`n"
    Write-Host '> repeated exact 128-byte probe lines with CRLF'
    $requests = 0
    do {
        Exchange ([Text.Encoding]::UTF8.GetBytes($exact)) $wakeExpected
        $requests++
    } while (-not $script:requestWindow -and $requests -lt $MaxBoundaryRequests)

    if (-not $script:requestWindow) { $null = Wait-Line '^UART_SCHED mode=requests ' }
    foreach ($window in @($idle, $script:requestWindow)) {
        if ($window -notmatch 'period_ms=10 threshold_us=15000 samples=100 max_us=(\d+) overruns=0 inference_wakes=\d+$' -or [int]$Matches[1] -gt 15000) {
            throw "Scheduling gate failed: $window"
        }
    }
    if ($pass -ne 'P4_MODEL_OK') { throw "Fixed-input regression failed: $pass" }
    Write-Host "P4_UART_OK exact_boundary_requests=$requests"
} finally {
    $serial.Dispose()
}
