# Requires exclusive port ownership. All card commands are read-only.
param(
    [string]$Port = 'COM5',
    [int]$BootTimeoutSeconds = 180,
    [switch]$AlreadyBooted,
    [switch]$NoCard
)
$ErrorActionPreference = 'Stop'
$serial = [IO.Ports.SerialPort]::new($Port, 115200)
$serial.WriteTimeout = 3000

function Wait-Line([string]$Pattern, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.ElapsedMilliseconds -lt $TimeoutMs) {
        $serial.ReadTimeout = [int][Math]::Max(1, $TimeoutMs - $clock.ElapsedMilliseconds)
        try { $line = $serial.ReadLine().TrimEnd("`r") } catch [TimeoutException] { break }
        Write-Host $line
        if ($line -match $Pattern) { return $line }
    }
    throw "Missing line matching $Pattern"
}

function Send-Line([string]$Command, [string]$Expected) {
    Write-Host "> $Command"
    $serial.Write($Command + "`n")
    $line = Wait-Line '^(OK |ERR )' 4000
    if ($line -notmatch $Expected) { throw "Expected $Expected, got $line" }
    return $line
}

function Read-Sectors([UInt64]$Lba, [int]$Count) {
    $bytes = 512 * $Count
    $line = Send-Line "sd read $Lba $Count" "^OK sd=read lba=$Lba blocks=$Count bytes=$bytes crc32=\[(.*?)\] guards=ok irq_hart=\d+ resume_hart=\d+ elapsed_us=\d+ reply_us=\d+$"
    if ($line -notmatch 'crc32=\[([0-9a-f, ]+)\]') { throw 'Malformed sector checksums' }
    $checksums = $Matches[1] -split ', '
    if ($checksums.Count -ne $Count -or @($checksums | Where-Object { $_ -notmatch '^[0-9a-f]{8}$' }).Count) {
        throw 'Unexpected sector checksum count or width'
    }
    return $checksums
}

try {
    $serial.Open()
    if (-not $AlreadyBooted) {
        $serial.DtrEnable = $false
        $serial.RtsEnable = $true
        Start-Sleep -Milliseconds 100
        $serial.DiscardInBuffer()
        $serial.RtsEnable = $false
        $null = Wait-Line '^P4_UART_READY .*transport=uart0-rx-irq$' ($BootTimeoutSeconds * 1000)
    }
    if ($NoCard) {
        1..2 | ForEach-Object {
            $null = Send-Line 'sd info' '^OK sd=no_response reply_us=\d+$'
        }
        $null = Send-Line 'echo sd-no-card-after' '^OK echo=sd-no-card-after '
        Write-Host 'P4_SD_NO_CARD_OK'
        return
    }
    $info = Send-Line 'sd info' '^OK sd=ready blocks=\d+ block_bytes=512 addressing=(block|byte) clock_hz=400000 width=1 '
    if ($info -notmatch 'blocks=(\d+)') { throw 'Missing card geometry' }
    $blocks = [UInt64]$Matches[1]
    if ($blocks -lt 4) { throw 'Insufficient card capacity' }

    $start = $blocks - 4
    $single = @(0..3 | ForEach-Object { Read-Sectors ($start + $_) 1 })
    $multi = @(Read-Sectors $start 4)
    if (($single -join ',') -ne ($multi -join ',')) { throw 'Single/multiple sector mismatch' }
    $null = Send-Line "sd read $blocks 1" '^ERR sd=Device\(Range\) '
    $last = $blocks - 1
    $null = Send-Line "sd read $last 2" '^ERR sd=Device\(Range\) '
    $null = Send-Line 'sd read 18446744073709551615 2' '^ERR sd=Device\(Range\) '
    $null = Send-Line 'sd write 0 1' '^ERR USE sd info '
    $timeout = Send-Line "sd test-timeout $start 4" '^ERR sd=timeout resume_hart=\d+ elapsed_us=\d+ '
    if ($timeout -notmatch 'elapsed_us=(\d+)' -or [UInt64]$Matches[1] -lt 250000) {
        throw "Timeout reported before its 250 ms deadline: $timeout"
    }
    $retry = @(Read-Sectors $start 4)
    if (($retry -join ',') -ne ($multi -join ',')) { throw 'Retry returned different sector checksums' }
    $null = Send-Line 'echo sd-uart-after' '^OK echo=sd-uart-after '
    $serial.Write("status`n")
    $null = Wait-Line '^P4_DMA_STATUS ' 4000
    Write-Host "P4_SD_OK blocks=$blocks compared=4 last_lba=$last"
} finally {
    $serial.Dispose()
}
