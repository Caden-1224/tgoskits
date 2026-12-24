"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const { join } = require("node:path");
const { Session, replay, save, csv, summary } = require("./monitor.js");
const Link = require("./serial.js");
const evidence = join(__dirname, "../../../project/evidence/p4-bsp");
const log = name => readFileSync(join(evidence, name));
// Hardware archives are deliberately not committed. Keep synthetic tests runnable anywhere.
const archived = existsSync(evidence) ? test : test.skip;
const parse = text => replay(Buffer.from(text), "raw.log");

function roundTrip(s) {
    const data = JSON.parse(save(s));
    data.results = data.runs = [];
    const copy = replay(Buffer.from(JSON.stringify(data)), "session.json");
    assert.equal(csv(copy), csv(s));
    assert.equal(csv(copy, true), csv(s, true));
    assert.deepEqual(copy.raw.slice(0, copy.size), s.raw.slice(0, s.size));
    assert.deepEqual(copy.errors, s.errors);
    return copy;
}

archived("#50 single-byte UTF-8 and CRLF fragments, NOHZ ns converted once", () => {
    const uart = log("50/reproduction/final-default-uart-live-check.log");
    const s = new Session("uart");
    for (const byte of Buffer.concat([uart, Buffer.from("OK echo=醒! reply_us=10\r\n")])) s.feed([byte]);
    s.close();
    assert.equal(s.tail.at(-1), "OK echo=醒! reply_us=10");
    assert.deepEqual(s.errors, []);
    assert.ok(s.board.status && s.board.demo && s.board.echo && !s.board.bench);
    const [r] = s.runs;
    assert.equal(r.samples.length, 128);
    assert.equal(r.samples[0].late_ns, 7698812);
    assert.equal(summary(r).p99_us, 8085.312);
    assert.match(csv(s, true), /,1,14916483625,14924182437,7698812,/);
    assert.equal(roundTrip(s).runs[0].state, "complete");
    const missing = parse(uart.toString().replace(/^RV32_NOHZ_WAKE sample=12 .*\n/m, ""));
    assert.equal(missing.runs[0].state, "incomplete");
});

archived("#51 board, PC and recovery counters stay separate", () => {
    const irq = log("51/reproduction/final-irq-run.log");
    const s = parse(irq);
    assert.deepEqual(s.errors, []);
    const rows = s.runs.map(summary);
    assert.deepEqual(rows.map(f => [f.observed, f.skipped, f.p99_us, f.overflows]),
        [[986,14,13097,0], [563,437,63984,0], [814,186,45099,11]]);
    assert.equal(s.runs[1].host.rtt.p99_us, 342244);
    const b = rows[2];
    assert.deepEqual([b.echo_ok, b.pc_unique, b.pc_missing, b.recovery_unique], [157,137,263,20]);
    assert.equal(csv(s, true), "");
    roundTrip(s);
    const damaged = parse(irq.toString().replace(/^.*OK echo=S100 .*\n/m, ""));
    assert.equal(damaged.runs[1].state, "incomplete");
    assert.equal(damaged.runs[2].state, "complete");
});

archived("failed poll, corrupt RX and truncated report cannot pass", () => {
    const irq = log("51/reproduction/final-irq-run.log");
    const poll = parse(log("51/reproduction/final-poll-run.log"));
    assert.match(poll.errors[0].reason, /Timeout/);
    assert.equal(poll.runs.length, 0);
    const rejected = parse(log("51/reproduction/rejected-irq-run1.log"));
    assert.deepEqual(rejected.runs.map(r => r.state), ["complete", "incomplete", "incomplete"]);
    roundTrip(rejected);
    const cut = irq.subarray(0, irq.indexOf("P4_BENCH_REPORT_OK") + 3);
    assert.equal(parse(cut).runs[0].state, "incomplete");
    assert.equal(parse(irq.toString().replace(/^.*P4_BENCH_RX .*case=idle .*\n/m, "")).runs[0].state, "incomplete");
});

// Synthetic v1 vectors only. Two received IDs (0, 399) and one skipped release.
const devices = "P4_DEVICES v=1 group=B transport=uart0-rx-irq irq_target=1 isr_cpu=1 consumer_cpu=1 experiment=1\n";
const start = "P4_EXP_START v=1 run=2 group=B case=burst period_ms=10 planned=1000 unit=us\n";
const sent = "P4_HOST_WRITE run=2 frames=400 bytes=4400 start_ms=202 end_ms=207\n";
const done = "P4_EXP_DONE v=1 run=2 state=complete observed=999 skipped=1\n";
const report = [
    "P4_EXP_REPORT v=1 run=2 group=B case=burst period_ms=10 planned=1000 observed=999 skipped=1 late_over_period=1 p50_us=11 p99_us=11 max_us=12000 window_ms=10002 start_us=300000 observer_cpu=0 consumer_cpu=1 isr_cpu=1 compute_cpu=0 work=12345",
    "P4_EXP_RX v=1 run=2 rx_bytes=44 frames=3 unique=2 duplicate=1 reordered=0 overflows=1 discarded_bytes=11 rejected=0",
    "P4_EXP_DATA v=1 run=2 first=1 us=12000,x",
    `P4_EXP_DATA v=1 run=2 first=3 us=${Array(998).fill(11).join(",")}`,
    `P4_EXP_SEEN v=1 run=2 bits=01${"00".repeat(48)}80`,
    "P4_EXP_END v=1 run=2 state=complete observed=999 skipped=1\n"
].join("\n");
const raw = devices + start + sent + done + report + "OK echo=recovered reply_us=99\n";

test("v1 raw runner stream, sample units, SEEN bit order, CSV and re-export", () => {
    const s = parse(raw);
    assert.deepEqual(s.errors, []);
    const [r] = s.runs;
    assert.deepEqual(r.seen, [0,399]);
    assert.equal(r.recovered, true);
    assert.equal(summary(r).pc_missing, 398);
    assert.equal(summary(r).work, 12345);
    const tail = parse(raw.replace("rejected=0", "rejected=0 tail_bytes=217 tail_overruns=1"));
    assert.equal(summary(tail.runs[0]).tail_bytes, 217);
    assert.equal(summary(tail.runs[0]).tail_overruns, 1);
    assert.equal(summary(tail.runs[0]).rx_bytes, 44);
    assert.equal(r.samples[1].late_us, null);
    assert.match(csv(s, true), /,2,,,,320000,x\r\n/);
    assert.equal(csv(s, true).trim().split("\n").length, 1001);
    assert.equal(roundTrip(s).runs[0].config.run, 2);
    assert.equal(summary(parse(report).runs[0]).pc_sent, undefined);
});

test("#63 rejects complete reports with wrong cores or missing burst work or input", () => {
    const a = raw.replaceAll("group=B", "group=A").replaceAll("irq_target=1", "irq_target=0")
        .replaceAll("consumer_cpu=1", "consumer_cpu=0").replaceAll("isr_cpu=1", "isr_cpu=0");
    assert.equal(parse(a).runs[0].state, "complete");
    for (const bad of [a.replace("observer_cpu=0", "observer_cpu=1"),
        raw.replace("work=12345", "work=12345 observer_hart=1 first_wrong_point=3"),
        raw.replaceAll("isr_cpu=1", "isr_cpu=0"), raw.replaceAll("consumer_cpu=1", "consumer_cpu=0"),
        raw.replace("compute_cpu=0", "compute_cpu=1"), raw.replace("work=12345", "work=0"),
        raw.replace(/rx_bytes=44 .+/, "rx_bytes=0 frames=0 unique=0 duplicate=0 reordered=0 overflows=0 discarded_bytes=0 rejected=0 tail_bytes=353 tail_overruns=1")
            .replace(/bits=\w+/, `bits=${"0".repeat(100)}`)]) {
        assert.equal(parse(bad).runs[0].state, "incomplete");
    }
});

test("#63 paired runner logs require both trials, actual writes and recovery", () => {
    const idle = raw.slice(devices.length).replace(sent, "").replaceAll("run=2", "run=1").replaceAll("case=burst", "case=idle")
        .replace("frames=3 unique=2 duplicate=1", "frames=0 unique=0 duplicate=0").replace(/bits=\w+/, `bits=${"0".repeat(100)}`);
    const paired = devices + "> exp start idle\n" + idle + "> exp start burst\n" + raw.slice(devices.length) + "P4_HOST_END group=B rounds=1\n";
    const s = parse(paired);
    assert.deepEqual(s.errors, []);
    assert.deepEqual(s.runs.map(r => r.config.run), [1, 2]);
    assert.equal(s.board.hostEnd.rounds, 1);
    for (const bad of [paired.replace(idle, ""), paired.replace(sent, ""), paired.replace("OK echo=recovered", "lost")]) {
        assert.match(parse(bad).errors.at(-1).reason, /missing runner/);
    }
});

test("v1 rejects gaps, mixed runs, invalid units, changed summary, malformed UTF-8 and unfinished capture", () => {
    for (const bad of [raw.replace("first=3", "first=4"), raw.replace("run=2 first", "run=1 first"),
        raw.replace(done, ""), raw.replace("unit=us", "unit=ns"), raw.replace("p99_us=11", "p99_us=99"), raw.replace("bits=01", "bits=00"),
        Buffer.concat([Buffer.from(devices + start), Buffer.from([255,10])]), devices + start + done]) {
        const s = parse(bad);
        assert.ok(s.errors.length);
        assert.ok(!s.runs.some(r => r.state === "complete"));
    }
    const s = parse(devices + start + "ESP-ROM:esp32p4\n" + raw);
    assert.deepEqual(s.runs.map(r => r.state), ["incomplete", "complete"]);
    assert.notEqual(s.runs[0].id, s.runs[1].id);
    assert.equal(s.runs[0].samples.length, 0);
});

function ioStart(run, mode = "gdma", kind = "normal") {
    return `P4_IO_START run=${run} mode=${mode} planned=3 period_ms=10 lba=30535676 blocks=4 read_hart=1 check_hart=0 queue_depth=2 start_kind=${kind}\n`;
}

function ioResult(run, { mode = "gdma", outcome = "pass", duration = 30000, bytes = 2048 } = {}) {
    return `P4_IO_SAMPLES run=${run} offset=0 values=4,-,7\n` +
        `P4_IO_RESULT run=${run} mode=${mode} result=${outcome} planned=3 samples=2 skips=1 p50_us=4 p99_us=7 max_us=7 ` +
        `verified_bytes=${bytes} tail_bytes=0 duration_us=${duration} queue_high=${bytes ? 1 : 0} background=3 errors=0 error=- queue_free=2\n`;
}

const ioTrace = "P4_IO_TXN run=1 seq=1 lba=30535676 read_us=15000 copy_us=15020 enqueue_us=15025 " +
    "resume_us=15030 check_us=15060 read_hart=1 copy_hart=1 check_hart=0 sd_irq_hart=1 gdma_irq_hart=1 sd_gen=2 gdma_gen=1 trace_clock_us=1\n";

test("#57 replays I/O samples, transfer trace and distinct run outcomes", () => {
    const valid = ioStart(1) + ioTrace + ioResult(1);
    const s = parse("P4_IO_MEMORY bytes=32768\nP4_UART_READY transport=uart0-rx-irq\n" + valid +
        ioStart(2, "idle") + ioResult(2, { mode: "idle", bytes: 0 }) +
        ioStart(3, "gdma", "timeout_probe") + ioResult(3, { outcome: "timeout", duration: 24000, bytes: 0 }) +
        "P4_IO_CARD_OK reader_hart=1\n");
    assert.deepEqual(s.errors, []);
    assert.equal(s.board.ioMemory, 32768);
    assert.deepEqual(s.runs.map(r => r.report.result), ["pass", "pass", "timeout"]);
    assert.deepEqual(s.runs[0].samples.map(p => p.late_us), [4, null, 7]);
    assert.equal(roundTrip(s).runs[0].transaction.sd_gen, 2);
    for (const invalid of [valid.replace("sd_gen=2", "sd_gen=0"), valid.replace("offset=0", "offset=1"),
        valid.replace("max_us=7", "max_us=8"), valid.replace("queue_free=2", "queue_free=1"),
        valid.replace(ioTrace, ""), valid.replace(ioResult(1), "")]) {
        assert.equal(parse(invalid).runs[0].state, "incomplete");
    }
});

function mock(onWrite, sleep) {
    const s = new Session("mock");
    const writes = [];
    let now = 0, rx;
    const port = { readable: new ReadableStream({ start(c) { rx = c; } }),
        writable: new WritableStream({ write(bytes) {
            const text = Buffer.from(bytes).toString();
            writes.push(text);
            const reply = onWrite(text);
            if (reply) rx.enqueue(Buffer.from(reply));
        } }), close() {} };
    const link = new Link(s, port, () => now, async ms => { now += ms; await sleep?.(ms); });
    return { s, link, writes };
}

test("Web Serial stream gates v1, sends one run-specific burst, exports and checks recovery", async () => {
    const { s, link, writes } = mock(text => {
        if (text === "devices\n") return devices;
        if (text === "exp start burst\n") return start;
        if (text.startsWith("load ")) return done;
        if (text === "\n") return "ERR EMPTY_COMMAND reply_us=1\n";
        if (text === "exp export\n") return report;
        if (text === "echo recovered\n") return "OK echo=recovered reply_us=3\n";
    });
    assert.equal(link.allowed("exp start burst"), false);
    s.feed(Buffer.from("P4_UART_READY transport=uart0-rx-irq\n"));
    await link.send("devices");
    await link.send("exp start burst");
    assert.equal(writes[2].length, 4400);
    assert.match(writes[2], /^load 2 000\n.*load 2 399\n$/s);
    assert.deepEqual(writes.slice(3), ["\n", "exp export\n", "echo recovered\n"]);
    await link.disconnect();
    assert.deepEqual(s.errors, []);
    assert.equal(roundTrip(s).runs[0].tx.count, 400);
});

test("query and export a finished v1 run after attaching late", async () => {
    const { s, link } = mock(text => text === "exp status\n" ? "P4_EXP_STATUS v=1 run=2 state=complete\n" : report);
    s.feed(Buffer.from(devices));
    assert.equal(link.allowed("exp export"), false);
    await link.send("exp status");
    await link.send("exp export");
    assert.equal(link.allowed("exp export"), false);
    await link.disconnect();
    assert.equal(roundTrip(s).runs[0].state, "complete");
});

test("stop during delay suppresses load, preserves partial export and allows next run", async () => {
    const partial = report.replace("observed=999", "observed=1").replace("p50_us=11 p99_us=11", "p50_us=12000 p99_us=12000")
        .replace(/^.*first=3 .*\n/m, "").replace("state=complete observed=999", "state=incomplete observed=1")
        .replace("frames=3 unique=2 duplicate=1", "frames=0 unique=0 duplicate=0").replace(/bits=\w+/, `bits=${"0".repeat(100)}`);
    const { s, link, writes } = mock(text => {
        if (text.startsWith("exp start")) return start;
        if (text === "\nexp stop\n") return done.replace("complete observed=999", "incomplete observed=1");
        if (text === "exp export\n") return partial;
        if (text === "echo recovered\n") return "OK echo=recovered reply_us=7\n";
    }, async ms => {
        if (ms === 200) {
            assert.equal(link.allowed("exp start burst"), false);
            await link.send("exp stop");
        }
    });
    s.feed(Buffer.from(devices));
    await link.send("exp start burst");
    assert.ok(!writes.some(t => t.startsWith("load")));
    assert.equal(link.allowed("exp start idle"), true);
    s.feed(Buffer.from(raw.slice(devices.length).replaceAll("run=2", "run=3")));
    await link.disconnect();
    assert.deepEqual(roundTrip(s).runs.map(r => [r.state, r.samples.length]), [["incomplete", 2], ["complete", 1000]]);
});

test("#57 Web Serial can stop an acknowledged I/O run and replay its drained result", async () => {
    let stopped = false;
    const { s, link, writes } = mock(text => {
        if (text === "io run gdma\n") return ioStart(1);
        if (text === "status\n") return "P4_IO_STATUS run=1 mode=gdma state=running samples=2 verified_bytes=2048\n";
        if (text === "stop\n") return "OK io=draining reply_us=9\n" + ioTrace + ioResult(1, { outcome: "cancelled", duration: 20000 });
    }, async () => {
        if (!stopped && link.allowed("stop")) {
            stopped = true;
            assert.equal(link.allowed("io run cpu"), false);
            await link.send("status");
            await link.send("stop");
        }
    });
    assert.equal(link.allowed("io run gdma"), false);
    s.feed(Buffer.from("I/O: io run idle|cpu|gdma | io test-timeout | status | stop\n"));
    await link.send("io run gdma");
    assert.deepEqual(writes, ["io run gdma\n", "status\n", "stop\n"]);
    assert.equal(link.allowed("io run gdma"), true);
    await link.disconnect();
    assert.equal(roundTrip(s).runs[0].report.result, "cancelled");
});

test("#57 card probe reports board reply without starting a run", async () => {
    const { s, link, writes } = mock(() => "OK sd=ready blocks=30535680 block_bytes=512 addressing=block clock_hz=400000 width=1 reply_us=71545\n");
    assert.equal(link.allowed("sd info"), false);
    s.feed(Buffer.from("I/O: io run idle|cpu|gdma | io test-timeout | status | stop\n"));
    await link.send("sd info");
    assert.deepEqual(writes, ["sd info\n"]);
    assert.deepEqual(s.board.card, { blocks: 30535680, blockBytes: 512 });
    s.feed(Buffer.from("OK sd=no_response reply_us=50000\n"));
    assert.deepEqual(s.board.card, { absent: true });
    assert.equal(s.runs.length, 0);
    await link.disconnect();
});

test("#57 runs all three comparisons in order or stops without sending the next run", async () => {
    for (const cancel of [false, true]) {
        let stopped = false;
        const { s, link, writes } = mock(text => {
            if (text === "io run idle\n") return ioStart(2, "idle") + ioResult(2, { mode: "idle", bytes: 0 });
            if (text === "io run cpu\n") return ioStart(3, "cpu") + (cancel ? "" :
                ioTrace.replace("run=1", "run=3").replace("gdma_irq_hart=1", "gdma_irq_hart=-").replace("gdma_gen=1", "gdma_gen=0") + ioResult(3, { mode: "cpu" }));
            if (text === "stop\n") return ioResult(3, { mode: "cpu", outcome: "cancelled", duration: 26000, bytes: 0 });
            if (text === "io run gdma\n") return ioStart(4) + ioTrace.replace("run=1", "run=4") + ioResult(4);
        }, async () => {
            if (cancel && !stopped && s.active?.config.mode === "cpu" && link.allowed("stop")) {
                stopped = true;
                await link.send("stop");
            }
        });
        s.feed(Buffer.from("I/O: io run idle|cpu|gdma | io test-timeout | status | stop\n"));
        const running = link.compareIO();
        assert.equal(link.allowed("io run gdma"), false);
        assert.equal((await running).result, cancel ? "cancelled" : "pass");
        assert.deepEqual(writes, ["io run idle\n", "io run cpu\n", cancel ? "stop\n" : "io run gdma\n"]);
        assert.equal(link.allowed("io run gdma"), true);
        await link.disconnect();
    }
});

test("disconnect, reset or missing acknowledgement prevents the queued burst", async () => {
    for (const mode of ["disconnect", "reset", "timeout"]) {
        const { s, link, writes } = mock(() => mode === "timeout" ? null : start, async ms => {
            if (ms !== 200) return;
            if (mode === "disconnect") await link.disconnect();
            else s.feed(Buffer.from("rst:0x1\n"));
        });
        s.feed(Buffer.from(devices));
        await assert.rejects(link.send("exp start burst"));
        await link.disconnect();
        assert.deepEqual(writes, ["exp start burst\n"]);
        assert.equal(roundTrip(s).runs[0].state, "incomplete");
    }
});
