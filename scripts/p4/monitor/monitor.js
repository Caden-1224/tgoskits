"use strict";

// Shared byte stream for Web Serial, PowerShell transcripts and saved sessions.
const MAX_BYTES = 4 * 1024 * 1024;
const FORMAT = "p4-monitor/1";
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });
const cases = ["idle", "steady", "burst"];
const ioCommand = /^io (?:run (idle|cpu|gdma)|(test-timeout))\n$/;

function check(ok, message = "invalid frame") {
    if (!ok) throw new Error(message);
}

function fields(line) {
    const result = Object.create(null);
    for (const word of line.split(/ +/).slice(1)) {
        const m = /^(\w+)=([^=\s]+)$/.exec(word);
        check(m && !(m[1] in result));
        result[m[1]] = !["bits", "us"].includes(m[1]) && /^\d+$/.test(m[2]) ? Number(m[2]) : m[2];
    }
    return result;
}

function numbers(f, names) {
    for (const k of names.split(" ")) check(Number.isSafeInteger(f[k]) && f[k] >= 0, `invalid ${k}`);
}

function sequence(ids, sent) {
    const valid = ids.filter(n => sent == null || n < sent);
    const unique = new Set(valid).size;
    return { sent, unique, missing: sent == null ? null : sent - unique, invalid: ids.length - valid.length,
        duplicate: valid.length - unique, reordered: valid.filter((n, i) => i && n < valid[i - 1]).length };
}

class Session {
    constructor(source, id = crypto.randomUUID()) {
        this.source = source;
        this.id = id;
        this.raw = new Uint8Array(MAX_BYTES);
        this.size = this.start = 0;
        this.events = [];
        this.tail = [];
        this.runs = [];
        this.errors = [];
        this.board = {};
        this.boot = 0;
        this.overflows = 0;
        this.active = null;
        this.closed = false;
    }

    feed(bytes) {
        check(!this.closed && this.size + bytes.length <= MAX_BYTES, "capture limit / closed");
        this.raw.set(bytes, this.size);
        for (const byte of bytes) {
            this.size++;
            if (byte !== 10) continue;
            const frame = this.raw.subarray(this.start, this.size - 1);
            this.start = this.size;
            try {
                check(frame.length <= 16384, "oversize line");
                const line = decoder.decode(frame).replace(/\r$/, "").replace(/\x1b\[[\d;]*m/g, "");
                this.tail.push(line);
                if (this.tail.length > 100) this.tail.shift();
                check(!/[\x00-\x08\x0b-\x1f]/.test(line), "damaged line");
                this.line(line.replace(/^\[\s*\d+ us\] /, "").trimEnd());
            } catch (e) {
                this.fail(e.message);
            }
        }
    }

    begin(kind, config) {
        if (this.active) this.fail("new start before end");
        const run = { id: `${this.id}/${this.runs.length + 1}`, boot: this.boot, kind,
            config: { ...config }, state: "sampling", samples: [] };
        this.runs.push(run);
        this.active = run;
        return run;
    }

    fail(reason) {
        if (this.active) {
            this.active.state = "incomplete";
            this.active.reason = reason;
            if (["bench", "exp", "io"].includes(this.active.kind)) this.board.blocked = true;
            this.active = null;
        }
        if (this.errors.length < 100) this.errors.push({ offset: this.size, reason });
    }

    finish() {
        this.active.state = "complete";
        this.active = null;
    }

    close(reason = "EOF") {
        if (this.closed) return;
        this.closed = true;
        this.end = reason;
        if (this.start < this.size) this.fail(`truncated frame / ${reason}`);
        else if (this.active) this.fail(reason);
        for (const r of this.runs) {
            if (r.kind !== "bench") continue;
            const h = r.host?.result;
            const pc = traffic(r);
            if (r.state === "complete" && (pc.invalid || pc.recovery.invalid || (h &&
                ((h.completed ?? h.received ?? 0) !== pc.unique || h.duplicate !== pc.duplicate ||
                 h.reordered !== pc.reordered || (h.missing ?? h.loss) !== pc.missing ||
                 h.overflow_lines !== r.overflowLines || (h.recovery && h.recovery !==
                    `${pc.recovery.unique}/${pc.recovery.sent}`))))) {
                r.state = "incomplete";
                r.reason = "numbered replies disagree with host record";
                this.fail(`${r.id} ${r.reason}`);
            }
        }
    }

    // TX is journaled at its RX byte offset. Replays never write to a port.
    event(type, text, host_ms) {
        check(!this.closed && ["tx", "abort", "written"].includes(type) && typeof text === "string", "bad event");
        this.events.push({ offset: this.size, type, text, host_ms });
        if (type === "abort") return this.fail(text);
        const command = /^bench start (idle|steady|burst)\n$/.exec(text);
        const exp = /^exp start (idle|burst)\n$/.exec(text);
        const io = ioCommand.exec(text);
        if (type === "tx" && io) {
            check(!this.active && this.board.io, "I/O unavailable");
            const run = this.begin("io", { mode: io[1] ?? "gdma", start_kind: io[2] ? "timeout_probe" : "normal" });
            run.awaitingAck = true;
            run.overflows = 0;
        } else if (type === "tx" && exp) {
            check(!this.active && this.board.devices?.experiment === 1, "experiment unavailable");
            const run = this.begin("exp", { case: exp[1], group: this.board.devices.group });
            run.tx = { count: 0, bytes: 0 };
            run.awaitingAck = true;
        } else if (type === "tx" && command) {
            check(this.board.bench && !this.active, "start outside bench session");
            const r = this.bench(command[1]);
            r.awaitingAck = true;
            r.tx = { count: 0, recovery: 0, bytes: 0 };
        } else if (type === "written" && this.active?.tx) {
            const previous = this.events[Number(text)];
            check(previous?.type === "tx", "missing TX");
            const payload = previous.text;
            const tx = this.active.tx;
            if (this.active.kind === "exp" && payload.startsWith("load ")) {
                const lines = payload.trimEnd().split("\n");
                check(lines.length === 400 && lines.every((line, i) => line === `load ${this.active.config.run} ${String(i).padStart(3, "0")}`), "bad load journal");
                Object.assign(tx, { count: lines.length, bytes: encoder.encode(payload).length,
                    start_host_ms: previous.host_ms, end_host_ms: host_ms });
                return;
            }
            if (!payload.startsWith("echo ")) return;
            tx[payload.startsWith("echo R") ? "recovery" : "count"] += payload.split("\n").length - 1;
            tx.bytes += encoder.encode(payload).length;
        }
    }

    integratedIO(line) {
        const f = fields(line);
        const frame = line.split(" ", 1)[0];
        if (frame === "P4_IO_MEMORY") {
            numbers(f, "bytes");
            this.board.ioMemory = f.bytes;
            return;
        }
        numbers(f, "run");
        if (frame === "P4_IO_STATUS") {
            if (f.run === 0) {
                check(f.state === "ready", "invalid idle I/O status");
            } else {
                numbers(f, "samples verified_bytes");
                check(["idle", "cpu", "gdma"].includes(f.mode) && ["running", "draining"].includes(f.state),
                    "invalid active I/O status");
            }
            this.board.io = true;
            this.board.ioStatus = f;
            return;
        }
        if (frame === "P4_IO_START") {
            numbers(f, "planned period_ms lba blocks read_hart check_hart queue_depth");
            check(f.run > 0 && f.planned > 0 && f.planned <= 1000 && f.period_ms > 0 && f.blocks > 0 &&
                f.queue_depth > 0 && [0, 1].includes(f.read_hart) && f.check_hart === 0 &&
                ["idle", "cpu", "gdma"].includes(f.mode) &&
                (f.start_kind === "normal" || (f.mode === "gdma" && f.start_kind === "timeout_probe")), "invalid I/O start");
            const r = this.active ?? this.begin("io", f);
            check(r.kind === "io" && !r.started && r.config.mode === f.mode &&
                r.config.start_kind === f.start_kind, "I/O start mismatch");
            Object.assign(r.config, f);
            r.started = true;
            r.awaitingAck = false;
            r.overflows ??= 0;
            this.board.io = true;
            return;
        }
        const r = this.active;
        check(r?.kind === "io" && r.started && f.run === r.config.run, "I/O record without matching start");
        const c = r.config;
        if (frame === "P4_IO_PROGRESS") {
            numbers(f, "samples verified_bytes blocks queue_high max_us");
            check(f.mode === c.mode && f.samples <= c.planned && f.blocks * 512 === f.verified_bytes &&
                f.queue_high <= c.queue_depth, "invalid I/O progress");
            r.progress = f;
        } else if (frame === "P4_IO_TXN") {
            numbers(f, "seq lba read_us copy_us enqueue_us resume_us check_us read_hart copy_hart check_hart sd_irq_hart sd_gen gdma_gen trace_clock_us");
            check(!r.transaction && c.mode !== "idle" && f.seq > 0 && f.sd_gen > 0 && f.lba === c.lba &&
                f.read_us <= f.copy_us && f.copy_us <= f.enqueue_us && f.enqueue_us <= f.resume_us && f.resume_us <= f.check_us &&
                f.read_hart === c.read_hart && f.copy_hart === c.read_hart && f.check_hart === c.check_hart &&
                [0, 1].includes(f.sd_irq_hart) && (c.mode === "gdma" ? [0, 1].includes(f.gdma_irq_hart) && f.gdma_gen > 0 :
                    f.gdma_irq_hart === "-" && f.gdma_gen === 0), "invalid I/O transaction");
            r.transaction = f;
        } else if (frame === "P4_IO_SAMPLES") {
            numbers(f, "offset");
            const values = String(f.values).split(",");
            check(f.values != null && f.offset === r.samples.length && values.length <= 24 &&
                f.offset + values.length <= c.planned, "I/O sample offsets");
            for (const value of values) {
                const late_us = value === "-" ? null : Number(value);
                check(late_us === null || (/^\d+$/.test(value) && Number.isSafeInteger(late_us)), "invalid I/O sample");
                r.samples.push({ sample: r.samples.length + 1, late_us });
            }
        } else if (frame === "P4_IO_RESULT") {
            numbers(f, "planned samples skips p50_us p99_us max_us verified_bytes tail_bytes duration_us queue_high background errors queue_free");
            const values = r.samples.map(p => p.late_us).filter(x => x !== null).sort((a, b) => a - b);
            const percentile = fraction => values[Math.ceil(values.length * fraction) - 1] ?? 0;
            const blockBytes = c.blocks * 512;
            check(f.mode === c.mode && f.planned === c.planned && f.samples === values.length &&
                f.samples + f.skips === r.samples.length && f.p50_us === percentile(0.50) &&
                f.p99_us === percentile(0.99) && f.max_us === percentile(1) &&
                f.verified_bytes % blockBytes === 0 && f.tail_bytes % blockBytes === 0 &&
                f.duration_us <= c.planned * c.period_ms * 1000 && f.queue_high <= c.queue_depth &&
                ["pass", "timeout", "cancelled", "error"].includes(f.result), "I/O result disagrees with samples or configuration");
            check(f.result === "error" ? f.errors > 0 && f.error !== "-" : f.errors === 0 && f.error === "-" &&
                f.queue_free === c.queue_depth, "invalid I/O drain");
            check((f.result !== "pass" || (c.start_kind === "normal" && r.samples.length === c.planned &&
                f.duration_us === c.planned * c.period_ms * 1000 && r.overflows === 0 &&
                (c.mode === "idle" ? f.verified_bytes === 0 && f.tail_bytes === 0 : (f.verified_bytes > 0 && r.transaction)))) &&
                (f.result !== "timeout" || c.start_kind === "timeout_probe"), "unexpected I/O outcome");
            r.report = f;
            this.finish();
        } else {
            check(false, "unknown I/O record");
        }
    }

    bench(name) {
        const r = this.begin("bench", { ...this.board.bench, case: name });
        r.echoes = [];
        r.recovery = [];
        r.overflowLines = 0;
        return r;
    }

    line(line) {
        const r = this.active;
        const b = this.board;
        let m;
        if (/^(ESP-ROM:|rst:|P4_BOOT_PHASE phase=app_main\b|ArceOS \| esp32p4)/.test(line)) {
            if (r) this.fail("board reset");
            if (/^ESP-ROM:/.test(line) || b.ready || b.echo || b.status || b.demo || b.devices || b.lastRun || r) {
                this.board = {};
                this.boot++;
            }
            return;
        }
        if ((m = /^Firmware: (.+)/.exec(line))) b.firmware = m[1];
        else if ((m = /^P4_SMP_START online=([01,]+) /.exec(line))) b.online = m[1];
        else if ((m = /^Serial console ready \(([^)]+)\)/.exec(line))) {
            if (r) this.fail("console restarted");
            this.board = { firmware: b.firmware, online: b.online, ioMemory: b.ioMemory, transport: m[1], ready: true };
        } else if (line.startsWith("P4_UART_READY ")) {
            if (r) this.fail("console restarted");
            this.board = { firmware: b.firmware, online: b.online, ioMemory: b.ioMemory, transport: fields(line).transport, ready: true };
        } else if (line.startsWith("P4_UART_BENCH_READY ")) {
            if (r) this.fail("benchmark restarted");
            delete b.bench;
            const f = fields(line);
            numbers(f, "cpu task_priority rx_poll_ms");
            check([0, 1].includes(f.cpu) && ((f.mode === "irq" && f.transport === "uart0-rx-irq") ||
                (f.mode === "poll" && f.transport === "uart0-poll")), "unsupported bench transport");
            this.board = { firmware: b.firmware, ready: true, bench: f, transport: f.transport };
        } else if (line.startsWith("OK commands=help,echo_") || /^Info: .*echo <text>/.test(line)) b.echo = true;
        if (/^Live: watch .*\| timer .*\| stop$/.test(line)) b.demo = true;
        if (/^Info: status \|/.test(line)) b.status = true;
        if (line === "I/O: io run idle|cpu|gdma | io test-timeout | status | stop") b.io = true;
        if ((m = /^OK sd=ready blocks=(\d+) block_bytes=(\d+) .*reply_us=\d+$/.exec(line))) {
            b.card = { blocks: Number(m[1]), blockBytes: Number(m[2]) };
        } else if (/^OK sd=no_response /.test(line)) {
            b.card = { absent: true };
        } else if ((m = /^ERR sd=(\S+) reply_us=\d+$/.exec(line))) {
            b.card = { error: m[1] };
        }
        if (line.startsWith("Boot checks: ")) b.checks = line;
        if (line.startsWith("P4_UART_RX_OVERFLOW ")) {
            this.overflows++;
            if (r?.kind === "bench") r.overflowLines++;
            if (r?.kind === "io") r.overflows++;
        }
        if (/^(Timeout after |Recovery missing reply|P4_BENCH_ALL_FAIL|panicked at |ARCEOS_PANIC)/.test(line)) return this.fail(line);
        if (line.startsWith("P4_HOST_WRITE ")) {
            const f = fields(line);
            numbers(f, "run frames bytes start_ms end_ms");
            check(r?.kind === "exp" && r.config.run === f.run && r.config.case === "burst" && !r.tx &&
                f.frames === 400 && f.end_ms >= f.start_ms, "host write mismatch");
            r.tx = { count: f.frames, bytes: f.bytes, start_host_ms: f.start_ms, end_host_ms: f.end_ms };
            return;
        }
        if (/^P4_IO_(?:CARD|EMPTY)_OK\b/.test(line)) return;
        if (/^P4_IO_\w+ /.test(line)) return this.integratedIO(line);
        if (r?.kind === "io" && r.awaitingAck && /^ERR /.test(line)) {
            r.reason = line;
            r.state = "incomplete";
            this.active = null;
            return;
        }
        const last = this.runs.at(-1);
        if (line.startsWith("OK echo=recovered ") && !r && last?.kind === "exp" && last.ended && last.boot === this.boot) last.recovered = true;
        if (line.startsWith("ERR EMPTY_COMMAND ") && r?.kind === "exp" && r.done) return;
        if (line.startsWith("P4_EXP_START")) b.sawStart = true;
        if (line.startsWith("P4_HOST_END ")) {
            const end = fields(line);
            numbers(end, "rounds");
            const trials = this.runs.filter(x => x.kind === "exp" && x.boot === this.boot);
            check(trials.length === 2 * end.rounds && trials.every((x, i) => x.config.group === end.group &&
                x.config.case === (i % 2 ? "burst" : "idle") && x.ended && x.recovered && (i % 2 === 0 || x.tx?.count === 400)),
                "missing runner trials, traffic or recovery");
            b.hostEnd = end;
            return;
        }
        if (/^P4_(DEVICES|TASK|TASKS_END|EXP_\w+)\b/.test(line)) return this.experiment(line);
        if (line.startsWith("UART_SCHED ")) {
            const f = fields(line);
            numbers(f, "period_ms samples max_us threshold_us overruns");
            check(!r && ["idle", "requests"].includes(f.mode) && f.samples > 0 && f.overruns <= f.samples);
            const row = this.begin("UART_SCHED", { mode: f.mode, period_ms: f.period_ms, threshold_us: f.threshold_us });
            row.report = f;
            this.finish();
        } else if (line.startsWith("RV32_NOHZ_")) this.nohz(line);
        else if ((m = /^OK bench=start case=(idle|steady|burst) reply_us=\d+$/.exec(line))) {
            check(b.bench, "start without BENCH_READY");
            if (r?.awaitingAck) {
                check(r.config.case === m[1], "wrong start acknowledgement");
                r.awaitingAck = false;
            } else {
                check(!r, "duplicate start");
                this.bench(m[1]);
            }
        } else if (/^P4_BENCH_(REPORT|RX)/.test(line)) this.report(line);
        else if (/^P4_BENCH_HOST_(INPUT|RESULT|RTT) /.test(line)) this.host(line);
        else if (r?.kind === "bench" && line.startsWith("OK echo=")) {
            m = /^OK echo=([BSR])(\d{3}) reply_us=\d+$/.exec(line);
            check(!r.awaitingAck && m && (r.config.case === "burst" ? m[1] !== "S" :
                r.config.case === "steady" && m[1] === "S"), "unexpected echo");
            (m[1] === "R" ? r.recovery : r.echoes).push(Number(m[2]));
        } else if (r && line.startsWith("ERR ") && !(r.config.case === "burst" && line.startsWith("ERR EMPTY_COMMAND "))) {
            this.fail(line);
        }
    }

    experiment(line) {
        const tag = line.split(" ", 1)[0];
        const f = fields(line);
        const b = this.board;
        if (tag === "P4_DEVICES") delete b.devices;
        check(f.v === 1, "unsupported protocol");
        if (tag === "P4_DEVICES") {
            check(["A", "B", "C"].includes(f.group) && [0, 1].includes(f.experiment));
            check(f.transport === "uart0-rx-irq" || f.experiment === 0, "unsupported experiment transport");
            b.devices = f;
            return;
        }
        if (tag === "P4_TASK") {
            (b.pendingTasks ??= []).push(f);
            return;
        }
        if (tag === "P4_TASKS_END") {
            b.tasks = b.pendingTasks ?? [];
            delete b.pendingTasks;
            return;
        }
        numbers(f, "run");
        let r = this.active;
        if (tag === "P4_EXP_STATUS") {
            b.statusRecord = f;
            if (r?.config.run === f.run && ["complete", "incomplete"].includes(f.state)) r.done = f;
            return;
        }
        check(f.run > 0);
        if (tag === "P4_EXP_START" || tag === "P4_EXP_REPORT") {
            check(["A", "B", "C"].includes(f.group) && ["idle", "burst"].includes(f.case) &&
                f.period_ms === 10 && f.planned === 1000 && (!f.unit || f.unit === "us"), "invalid experiment config");
            if (tag === "P4_EXP_START") {
                check(f.unit === "us" && f.run > (b.lastRun ?? 0) && (!b.devices || b.devices.group === f.group), "duplicate run, wrong group or wrong unit");
                if (r && !r.awaitingAck) this.fail("new start before end");
                r = this.active ?? this.begin("exp", f);
                check(r.kind === "exp" && r.config.case === f.case && r.config.group === f.group, "wrong start acknowledgement");
                r.config = f;
                r.awaitingAck = false;
                b.lastRun = f.run;
                return;
            }
            if (!r) {
                // A raw capture may begin at `exp export`, after the window.
                check(!b.sawStart && f.run > (b.lastRun ?? 0) && (!b.statusRecord || b.statusRecord.run === f.run) &&
                    (!b.devices || b.devices.group === f.group), "stale export");
                r = this.begin("exp", f);
                b.lastRun = f.run;
            }
        }
        check(r?.kind === "exp" && r.config.run === f.run, "wrong experiment run");
        switch (tag) {
        case "P4_EXP_DONE":
            check(!r.report && !r.done && ["incomplete", "complete"].includes(f.state));
            numbers(f, "observed skipped");
            r.done = f;
            break;
        case "P4_EXP_REPORT":
            check(!r.report && f.case === r.config.case && f.group === r.config.group && (!b.sawStart || r.done), "missing DONE or report mismatch");
            numbers(f, "observed skipped late_over_period window_ms start_us work");
            if (f.observed) numbers(f, "p50_us p99_us max_us");
            check(f.observed + f.skipped <= f.planned && f.late_over_period <= f.observed);
            r.report = f;
            break;
        case "P4_EXP_RX":
            check(r.report && !r.rx, "missing report or duplicate RX");
            numbers(f, "rx_bytes frames unique duplicate reordered overflows discarded_bytes rejected");
            if ("tail_bytes" in f || "tail_overruns" in f) numbers(f, "tail_bytes tail_overruns");
            check(f.frames === f.unique + f.duplicate && f.reordered <= f.frames, "RX count mismatch");
            r.rx = f;
            break;
        case "P4_EXP_DATA":
            check(r.rx && !r.seen && f.first === r.samples.length + 1 && typeof f.us === "string", "missing or duplicate DATA");
            for (const value of f.us.split(",")) {
                const sample = r.samples.length + 1;
                check(sample <= r.report.planned && (value === "x" || (/^\d+$/.test(value) && Number.isSafeInteger(+value))), "bad sample");
                r.samples.push({ sample, deadline_us: r.report.start_us + sample * 10000, late_us: value === "x" ? null : +value });
            }
            break;
        case "P4_EXP_SEEN": {
            check(r.rx && !r.seen && /^[0-9a-f]{100}$/.test(f.bits), "invalid SEEN");
            r.seen = [];
            for (let i = 0; i < 400; i++) {
                const j = (i >> 3) * 2;
                if (parseInt(f.bits.slice(j, j + 2), 16) & (1 << (i % 8))) r.seen.push(i);
            }
            check(r.seen.length === r.rx.unique && (r.config.case !== "idle" || !r.seen.length), "SEEN count mismatch");
            break;
        }
        case "P4_EXP_END": {
            const p = r.report;
            const times = r.samples.map(s => s.late_us).filter(x => x !== null).sort((a, b) => a - b);
            const n = times.length;
            check(r.seen && n === p.observed && r.samples.length === n + p.skipped &&
                f.observed === n && f.skipped === p.skipped, "export count mismatch");
            if (n) check(p.p50_us === times[Math.ceil(n / 2) - 1] && p.p99_us === times[Math.ceil(n * 99 / 100) - 1] &&
                p.max_us === times[n - 1], "board/sample mismatch");
            if (r.done) check(r.done.state === f.state && (r.done.observed ?? n) === n &&
                (r.done.skipped ?? p.skipped) === p.skipped, "DONE/END mismatch");
            check(f.state === "incomplete" || (f.state === "complete" && r.samples.length === p.planned && n > 0), "incomplete experiment");
            if (f.state === "complete") {
                check(p.observer_cpu === 0 && (p.observer_hart ?? 0) === 0 && (p.first_wrong_point ?? 0) === 0 &&
                    p.consumer_cpu === Number(p.group === "B") && p.isr_cpu === Number(p.group !== "A") &&
                    (p.case !== "burst" || (p.compute_cpu === 0 && p.work > 0)), "experiment CPU or workload mismatch");
                check(p.case !== "burst" || (r.rx.rx_bytes > 0 && r.rx.unique > 0), "no valid burst frames in window");
            }
            r.ended = true;
            if (f.state === "incomplete") {
                this.fail("board marked experiment incomplete");
                b.blocked = false;
                return;
            }
            this.finish();
            break;
        }
        default: this.fail("unknown experiment record");
        }
    }

    nohz(line) {
        const tag = line.split(" ", 1)[0];
        if (tag === "RV32_NOHZ_START") {
            const f = fields(line);
            numbers(f, "samples sleep_ns sample_limit_ns");
            check(f.target === "p4" && f.samples > 0);
            this.begin("NOHZ", f);
            return;
        }
        const r = this.active;
        if (tag === "RV32_NOHZ_OK") {
            check(r?.kind === "NOHZ" && r.report, "missing NOHZ summary");
            this.finish();
        } else if (tag === "RV32_NOHZ_WAKE" || tag === "RV32_NOHZ_LATENCY") {
            check(r?.kind === "NOHZ" && !r.report, "unexpected NOHZ record");
            const f = fields(line);
            const n = r.config.samples;
            if (tag === "RV32_NOHZ_WAKE") {
                numbers(f, "sample deadline_ns resumed_ns");
                check(f.sample === r.samples.length + 1 && f.sample <= n, "missing or duplicate sample");
                check(f.resumed_ns >= f.deadline_ns, "early wake");
                r.samples.push({ ...f, late_ns: f.resumed_ns - f.deadline_ns });
            } else {
                numbers(f, "samples p50_ns p99_ns max_ns overruns");
                check(f.target === "p4" && f.samples === n && r.samples.length === n, "sample count mismatch");
                const t = r.samples.map(s => s.late_ns).sort((a, b) => a - b);
                check(f.p50_ns === t[Math.ceil(n * 50 / 100) - 1] && f.p99_ns === t[Math.ceil(n * 99 / 100) - 1] &&
                    f.max_ns === t[n - 1] && f.overruns === t.filter(x => x > r.config.sample_limit_ns).length,
                    "board/sample mismatch");
                r.report = f;
            }
        }
    }

    report(line) {
        const r = this.active;
        const f = fields(line);
        check(r?.kind === "bench" && !r.awaitingAck && f.case === r.config.case && f.mode === r.config.mode,
            "orphan or mismatched report");
        switch (line.split(" ", 1)[0]) {
        case "P4_BENCH_REPORT":
            numbers(f, "period_ms planned observed skipped late_over_period p50_us p99_us max_us window_ms");
            check(!r.report && f.period_ms === 10 && f.planned === 1000 && f.observed > 0 &&
                f.observed + f.skipped === f.planned && f.late_over_period <= f.observed &&
                f.p50_us <= f.p99_us && f.p99_us <= f.max_us && f.window_ms > 0, "invalid board summary");
            r.report = f;
            break;
        case "P4_BENCH_RX":
            numbers(f, "rx_bytes echo_ok overflows discarded_bytes window_ms");
            check(r.report && !r.rx && r.report.window_ms === f.window_ms, "missing report or RX mismatch");
            r.rx = f;
            break;
        case "P4_BENCH_REPORT_OK":
            check(r.rx, "missing RX");
            this.finish();
            break;
        default: this.fail("invalid report marker");
        }
    }

    // The #51 script appends PC summaries after all three board reports. They
    // carry no run ID, so never attach them to ambiguous repeated cases.
    host(line) {
        const [tag, data] = line.split(' pattern="');
        const f = fields(tag);
        check([...cases, "burst-recovery"].includes(f.case));
        const matches = this.runs.filter(r => r.boot === this.boot && r.kind === "bench" &&
            r.config.case === f.case.replace(/-recovery$/, ""));
        check(matches.length === 1, "ambiguous host summary");
        const r = matches[0];
        const key = (f.case.endsWith("-recovery") ? "recovery_" : "") + tag.split(" ")[0].slice("P4_BENCH_HOST_".length).toLowerCase();
        if (key === "result") numbers(f, "input_bytes" in f ? "input_bytes duplicate reordered loss overflow_lines" :
            "expected received missing duplicate reordered overflow_lines");
        r.host ??= {};
        check(!r.host[key], "duplicate host summary");
        if (data) f.pattern = data.replace(/"$/, "");
        r.host[key] = f;
    }
}

function traffic(r) {
    const h = r.host?.result;
    const sent = r.tx?.count ?? h?.commands ?? h?.expected ?? (h?.input_bytes === 0 ? 0 : null);
    const recovery = r.tx?.recovery ?? (typeof h?.recovery === "string" ? Number(h.recovery.split("/")[1]) : null);
    return { ...sequence(r.echoes, sent), recovery: sequence(r.recovery, recovery),
        bytes: r.tx?.bytes ?? h?.input_bytes ?? r.host?.input?.bytes };
}

function summary(r) {
    const f = r.report ?? {};
    const pc = r.kind === "bench" ? traffic(r) : { sent: r.tx?.count, bytes: r.tx?.bytes,
        missing: r.tx && r.seen && r.tx.count >= r.seen.length ? r.tx.count - r.seen.length : undefined };
    const us = k => f[k + "_ns"] == null ? f[k + "_us"] : f[k + "_ns"] / 1000;
    return { run_id: r.id, boot: r.boot, kind: r.kind, state: r.state, mode: r.config.mode,
        case: r.config.case, board_run: r.config.run, group: r.config.group, uart_task_cpu: r.config.cpu,
        observer_cpu: f.observer_cpu, consumer_cpu: f.consumer_cpu, isr_cpu: f.isr_cpu,
        compute_cpu: f.compute_cpu, work: f.work, period_ms: f.period_ms, recovered: r.recovered,
        write_start_host_ms: r.tx?.start_host_ms, write_end_host_ms: r.tx?.end_host_ms,
        sleep_ns: r.config.sleep_ns, planned: f.planned, observed: f.observed ?? f.samples,
        skipped: f.skipped ?? f.skips, late_over_period: f.late_over_period, overruns: f.overruns,
        p50_us: us("p50"), p99_us: us("p99"), max_us: us("max"), window_ms: f.window_ms,
        rx_bytes: r.rx?.rx_bytes, echo_ok: r.rx?.echo_ok, overflows: r.rx?.overflows,
        discarded_bytes: r.rx?.discarded_bytes, overflow_lines: r.overflowLines,
        tail_bytes: r.rx?.tail_bytes, tail_overruns: r.rx?.tail_overruns,
        frames: r.rx?.frames, unique: r.rx?.unique, duplicate: r.rx?.duplicate, reordered: r.rx?.reordered,
        rejected: r.rx?.rejected, valid_per_s: r.rx && f.window_ms ? Number((((r.rx.unique ?? r.rx.echo_ok) * 1000) / f.window_ms).toFixed(2)) : undefined,
        pc_sent: pc.sent, pc_bytes: pc.bytes, pc_unique: pc.unique, pc_missing: pc.missing, pc_duplicate: pc.duplicate,
        pc_reordered: pc.reordered, recovery_sent: pc.recovery?.sent, recovery_unique: pc.recovery?.unique,
        io_result: f.result, io_error: f.error, io_verified_bytes: f.verified_bytes, io_tail_bytes: r.kind === "io" ? f.tail_bytes : undefined,
        io_duration_us: f.duration_us, io_queue_high: f.queue_high, io_background: f.background,
        io_uart_overflows: r.overflows, io_lba: r.kind === "io" ? r.config.lba : undefined,
        io_read_hart: r.transaction?.read_hart, io_copy_hart: r.transaction?.copy_hart,
        io_check_hart: r.transaction?.check_hart, io_sd_irq_hart: r.transaction?.sd_irq_hart,
        io_gdma_irq_hart: r.transaction?.gdma_irq_hart };
}

function csv(s, samples = false) {
    const rows = samples ? s.runs.flatMap(r => r.samples.map(p => ({ run_id: r.id, state: r.state,
        sample: p.sample, deadline_ns: p.deadline_ns, resumed_ns: p.resumed_ns, late_ns: p.late_ns,
        deadline_us: p.deadline_us, late_us: p.late_us === null ? "x" : p.late_us }))) : s.runs.map(summary);
    if (!rows.length) return "";
    const cell = value => typeof value === "string" && !/^[a-z0-9][a-z0-9_./-]*$/i.test(value) ? "" : value;
    return [Object.keys(rows[0]), ...rows.map(Object.values)].map(row => row.map(cell).join(",") + "\r\n").join("");
}

function save(s) {
    let binary = "";
    for (let i = 0; i < s.size; i += 8192) {
        binary += String.fromCharCode(...s.raw.subarray(i, Math.min(s.size, i + 8192)));
    }
    return JSON.stringify({ format: FORMAT, id: s.id, source: s.source, end: s.end, serial: "115200 8N1",
        rawBase64: btoa(binary), events: s.events, board: s.board, errors: s.errors, overflows: s.overflows,
        runs: s.runs, results: s.runs.map(summary) }, null, 2);
}

function replay(bytes, name) {
    if (!name.toLowerCase().endsWith(".json")) {
        const s = new Session(name);
        s.feed(bytes);
        s.close();
        return s;
    }
    const data = JSON.parse(decoder.decode(bytes));
    check(data.format === FORMAT && typeof data.source === "string" && /^[a-f0-9-]{36}$/i.test(data.id) &&
        typeof data.rawBase64 === "string" && Array.isArray(data.events), "invalid session");
    // Re-derive results from the captured bytes, ignoring cached result tables.
    const raw = Uint8Array.from(atob(data.rawBase64), c => c.charCodeAt(0));
    check(raw.length <= MAX_BYTES, "capture too large");
    const s = new Session(data.source, data.id);
    for (const { offset, type, text, host_ms } of data.events) {
        check(Number.isInteger(offset) && offset >= s.size && offset <= raw.length, "invalid byte offset");
        s.feed(raw.subarray(s.size, offset));
        s.event(type, text, host_ms);
    }
    s.feed(raw.subarray(s.size));
    s.close(data.end ?? "snapshot");
    return s;
}

if (typeof module !== "undefined") {
    module.exports = { Session, replay, save, summary, csv, traffic, ioCommand };
    if (require.main === module) {
        const [file, format = "csv"] = process.argv.slice(2);
        check(file && ["csv", "samples", "json"].includes(format), "node monitor.js FILE [csv|samples|json]");
        const s = replay(require("node:fs").readFileSync(file), file);
        process.stdout.write(format === "json" ? save(s) : csv(s, format === "samples"));
        if (s.errors.length) {
            console.error(s.errors);
            process.exitCode = 1;
        }
    }
}
