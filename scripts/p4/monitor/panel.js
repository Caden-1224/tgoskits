"use strict";

const el = id => document.getElementById(id);
const buttons = document.querySelectorAll("[data-cmd]");
const viewButtons = document.querySelectorAll("[data-view]");
function openView(view) {
    for (const button of viewButtons) {
        const active = button.dataset.view === view;
        button.setAttribute("aria-pressed", String(active));
        el(button.getAttribute("aria-controls")).hidden = !active;
    }
}
for (const button of viewButtons) button.onclick = () => openView(button.dataset.view);
let session, link, offline = false, opening = false, note = "", ioNote = "", ioSelection;
const show = x => x == null || x === "na" ? "—" : x;

function plot(run) {
    const canvas = el("plot");
    const points = run?.samples ?? [];
    canvas.hidden = !points.length || !!session?.active;
    canvas.style.display = canvas.hidden ? "none" : "block";
    el("caption").textContent = session?.active ? "窗口结束后绘图" :
        !run ? "等待板端记录" : !points.length ? "无逐点样本，仅显示板端汇总。" :
        `${run.kind === "NOHZ" ? "启动 NOHZ 探针" : "实验"} · 序号 1–${points.length} · 迟到 µs · 橙色为跳过 · ${run.state}`;
    if (canvas.hidden) return;
    const ctx = canvas.getContext("2d");
    const values = points.map(p => p.late_ns == null ? p.late_us : p.late_ns / 1000);
    const max = Math.max(1, Math.ceil(Math.max(...values)));
    ctx.clearRect(0, 0, 1100, 168);
    ctx.fillStyle = "#aac2da";
    ctx.font = "14px monospace";
    ctx.fillText(max, 0, 14);
    ctx.fillText("0", 0, 160);
    ctx.fillRect(85, 155, 1010, 1);
    ctx.strokeStyle = "#67e5cf";
    ctx.beginPath();
    values.forEach((v, i) => {
        const x = 86 + i * 1005 / Math.max(1, values.length - 1);
        if (v == null) {
            ctx.fillStyle = "#ffaf5a";
            ctx.fillRect(x, 156, 2, 7);
        } else {
            const y = 154 - v / max * 144;
            if (values[i - 1] == null) ctx.moveTo(x, y);
            else ctx.lineTo(x, y);
            ctx.fillStyle = ctx.strokeStyle;
            ctx.fillRect(x, y, 2, 2);
        }
    });
    ctx.stroke();
}

const ioModes = [
    ["idle", "空载基线", "#acc1e3"],
    ["cpu", "CPU 复制", "#ffc486"],
    ["gdma", "GDMA 复制", "#75ead1"],
];
const ioOutcomes = { pass: "完成", timeout: "预期超时", cancelled: "已停止", error: "失败" };
const mib = bytes => (bytes / 1024).toLocaleString("zh-CN", { maximumFractionDigits: 1 });
const ioCards = new Map();

function element(tag, text, className) {
    const node = document.createElement(tag);
    node.textContent = text ?? "";
    if (className) node.className = className;
    return node;
}

for (const [mode, name, color] of ioModes) {
    const card = element("div", null, "io-card");
    card.style.setProperty("--accent", color);
    const header = element("header");
    const state = element("small");
    header.append(element("h3", name), state);
    const canvas = element("canvas");
    canvas.width = 520;
    canvas.height = 125;
    canvas.setAttribute("role", "img");
    canvas.setAttribute("aria-label", `${name}的周期任务迟到曲线`);
    const metrics = element("div", null, "io-metrics");
    const values = ["校验 KiB/s", "p99 µs", "最大 µs"].map(label => {
        const metric = element("div");
        const value = element("b", "—");
        metric.append(value, element("small", label));
        metrics.append(metric);
        return value;
    });
    const detail = element("p");
    const inspect = element("button", "查看本轮");
    inspect.setAttribute("aria-label", `查看${name}轮次`);
    card.append(header, canvas, metrics, detail, inspect);
    el("io-grid").append(card);
    ioCards.set(mode, { card, state, canvas, color, values, detail, inspect });
}

function ioPlot(canvas, run, scale, color) {
    const ctx = canvas.getContext("2d");
    const x0 = 70, y0 = 102, width = 443, height = 83;
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    ctx.font = "14px system-ui";
    ctx.fillStyle = "#abc2d5";
    ctx.fillText(`${scale} µs`, 0, 22);
    ctx.fillText("0", 0, y0 + 5);
    ctx.strokeStyle = "#304b61";
    for (const y of [y0, y0 - height / 2, y0 - height]) {
        ctx.beginPath();
        ctx.moveTo(x0, y);
        ctx.lineTo(x0 + width, y);
        ctx.stroke();
    }
    if (!run?.samples.length) return;
    const points = run.samples;
    const x = i => x0 + i * width / Math.max(run.config.planned - 1, 1);
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.65;
    ctx.beginPath();
    for (const [i, sample] of points.entries()) {
        if (sample.late_us === null) {
            ctx.fillStyle = "#ffc286";
            ctx.fillRect(x(i), y0 + 3, 1.8, 10);
            continue;
        }
        const y = y0 - sample.late_us / scale * height;
        if (points[i - 1]?.late_us == null) ctx.moveTo(x(i), y);
        else ctx.lineTo(x(i), y);
        ctx.fillStyle = color;
        ctx.fillRect(x(i), y, 1.5, 1.5);
    }
    ctx.stroke();
    ctx.lineWidth = 1;
}

function renderIO(s) {
    const trials = s?.runs.filter(r => r.kind === "io") ?? [];
    const current = s?.active?.kind === "io" ? s.active : null;
    const last = trials.at(-1);
    const reference = [...trials].reverse().find(r => r.started);
    const sameBoardRun = r => reference && r.boot === reference.boot && r.config.planned === reference.config.planned &&
        r.config.period_ms === reference.config.period_ms && r.config.lba === reference.config.lba &&
        r.config.blocks === reference.config.blocks && r.config.queue_depth === reference.config.queue_depth &&
        r.config.read_hart === reference.config.read_hart;
    const selected = ioModes.map(([mode]) => [...trials].reverse().find(r => sameBoardRun(r) &&
        r.config.mode === mode && r.report?.result === "pass"));
    const largest = Math.max(1, ...selected.map(r => r?.report.max_us ?? 0));
    const scale = Math.ceil(largest / 10 ** Math.floor(Math.log10(largest))) * 10 ** Math.floor(Math.log10(largest));
    const live = current?.progress;
    const boardStatus = s?.board?.ioStatus;
    const progress = Math.max(live?.samples ?? 0, boardStatus?.run === current?.config.run ? boardStatus?.samples ?? 0 : 0);
    const modeName = mode => ioModes.find(([key]) => key === mode)?.[1] ?? "";
    const report = last?.report;
    el("io-source").textContent = offline ? "离线回放" : link ? "实时串口 · USB / 115200" : s ? "串口已断开" : "ESP32-P4 / ArceOS";
    const draining = current && (current.stopRequested || boardStatus?.run === current.config.run && boardStatus.state === "draining");
    el("io-state").textContent = current ? `${modeName(current.config.mode)} · ${current.awaitingAck ? "等待板端" :
        current.samples.length ? `正在导出 ${current.samples.length} 个周期点` : draining ? "停止已发送，等待回收" :
        `${progress}/${current.config.planned} 采样 · ${mib(live?.verified_bytes ?? 0)} KiB 已校验`}` : report ?
        `轮次 ${report.run} · ${modeName(report.mode)} · ${ioOutcomes[report.result]}${report.result === "error" ? ` (${report.error})` : ""}` :
        last?.reason ?? (s?.board.io ? "固件已就绪，选择一种模式运行。" : "连接串口后探测固件，或载入实测日志。");
    const card = s?.board?.card;
    el("io-card-state").textContent = card?.absent ? "板端未收到 TF 卡响应" : card?.error ? `卡探测失败：${card.error}` : card ?
        `已识别 ${card.blocks.toLocaleString("zh-CN")} 个 ${card.blockBytes} B 逻辑块（只读）` : "TF 卡未探测";
    el("io-alert").textContent = ioNote;
    const bar = el("io-progress");
    bar.max = current?.config.planned ?? last?.config.planned ?? 300;
    bar.value = current ? progress : report ? report.samples + report.skips : 0;
    for (const [i, [mode]] of ioModes.entries()) {
        const entry = ioCards.get(mode);
        const row = selected[i];
        const f = row?.report;
        entry.card.dataset.selected = String(mode === current?.config.mode);
        entry.state.textContent = f ? `轮次 ${f.run}` : "待测";
        entry.inspect.disabled = !f;
        entry.inspect.onclick = () => { ioSelection = row; render(); };
        const metrics = f ? [mib(f.verified_bytes * 1e6 / f.duration_us), f.p99_us, f.max_us] : ["—", "—", "—"];
        metrics.forEach((value, index) => { entry.values[index].textContent = value; });
        entry.detail.textContent = f ? `${f.samples} 实到 · ${f.skips} 跳点 · 背景 ${f.background} 次 · 尾部 ${mib(f.tail_bytes)} KiB` : "等待完整数据";
        ioPlot(entry.canvas, row, scale, entry.color);
    }
    const c = reference?.config;
    el("io-meta").textContent = (c ? `${c.period_ms} ms × ${c.planned} · LBA ${c.lba} 起读 ${c.blocks} 块 · 队列深度 ${c.queue_depth}。` : "") +
        "曲线共用纵轴，橙色为跳点。吞吐仅计窗口内通过 CRC32 的字节。";
    const history = el("io-run");
    const finished = trials.filter(r => r.report);
    if (history.options.length !== finished.length + 1) {
        history.replaceChildren(new Option("跟随最新轮次", ""), ...finished.map((r, i) =>
            new Option(`轮次 ${r.report.run} · ${modeName(r.config.mode)} · ${ioOutcomes[r.report.result]}`, i)));
    }
    const choice = finished.indexOf(ioSelection);
    history.value = choice < 0 ? "" : String(choice);
    history.disabled = !finished.length;
    const traced = finished[choice] ?? finished.at(-1);
    const result = traced?.report;
    el("io-history-note").textContent = result ?
        `归还 ${result.queue_free}/${traced.config.queue_depth} 槽 · 窗内 ${mib(result.verified_bytes)} KiB · ${result.errors} 个错误${result.errors ? `（${result.error}）` : ""}` : "";
    const t = traced?.transaction;
    const topology = traced?.config ?? c;
    el("io-read").textContent = topology ? `SDMMC IDMAC · CPU${topology.read_hart} 读任务` : "SDMMC IDMAC 读块";
    el("io-copy").textContent = t ? `${modeName(traced.config.mode)} · CPU${t.copy_hart}` : "CPU memcpy / GDMA";
    el("io-check").textContent = "CPU0 · 有界队列";
    const container = el("io-trace");
    if (!t) {
        container.replaceChildren(element("p", traced ? "本轮没有完成并校验的读卡事务。可切换到 CPU 或 GDMA 通过轮次查看时间线。" :
            "通过一次读卡校验后显示跨任务时间线。", "io-empty"));
        return;
    }
    const timeline = element("ol", null, "io-txn");
    for (const [label, time] of [["读完成", t.read_us], ["复制完成", t.copy_us], ["入队", t.enqueue_us],
        ["校验任务恢复", t.resume_us], ["校验完成", t.check_us]]) {
        const step = element("li", label);
        step.append(element("b", `+${(time - t.read_us).toLocaleString("zh-CN")} µs`));
        timeline.append(step);
    }
    const irq = `SDMMC IRQ CPU${t.sd_irq_hart}` + (t.gdma_irq_hart === "-" ? "" : ` · GDMA IRQ CPU${t.gdma_irq_hart} / 代次 ${t.gdma_gen}`);
    container.replaceChildren(element("b", `轮次 ${traced.config.run} · 事务 ${t.seq} · SDMMC 代次 ${t.sd_gen}`), timeline,
        element("small", `${irq} · CPU${t.read_hart} → CPU${t.check_hart} · 队列观测峰值 ${traced.report.queue_high}/${traced.config.queue_depth} · 打点 ${t.trace_clock_us} µs`));
}

function render() {
    const s = session, b = s?.board ?? {}, active = s?.active;
    const phase = el("phase");
    phase.dataset.phase = offline ? "replay" : active ? "busy" : "live";
    phase.textContent = offline ? "离线回放" : opening ? "连接中" : !link ? (s ? "已断开" : "未连接") :
        active ? (active.done || active.report ? "测后导出中" : active.awaitingAck ? "等待开始" : "正式采样中") : "实时预览";
    if (s?.runs.length && !active) phase.textContent += " · 测后结果";
    el("connect").disabled = !!link || opening || !navigator.serial;
    el("disconnect").disabled = !link;
    el("file").disabled = !!link || opening;
    el("io-example").disabled = !!link || opening;
    el("io-compare").disabled = !link?.allowed("io run idle");
    el("command").disabled = el("send-command").disabled = !link;
    for (const button of buttons) button.disabled = !link?.allowed(button.dataset.cmd);
    el("legacy").hidden = !b.bench;
    for (const id of ["raw", "json", "csv", "samples"]) {
        el(id).disabled = !s || !!active || (id === "csv" && !s.runs.length) ||
            (id === "samples" && !s.runs.some(r => r.samples.length));
    }
    el("board").textContent = [b.firmware, b.transport, b.online && `在线核 ${b.online}`,
        b.devices ? `组 ${b.devices.group} · 实验 ${b.devices.experiment ? "支持" : "不支持"}` :
            b.bench ? `#51 UART 任务 CPU${b.bench.cpu}` : "等待能力记录 · 就绪后用 help / devices 探测",
        b.checks, s && `溢出通知 ${s.overflows}`].filter(Boolean).join(" · ");
    el("alert").textContent = [note || ioNote, s?.errors.at(-1)?.reason, b.blocked && "本轮异常，重新确认板端状态后重连。",
        !navigator.serial && !offline && "当前浏览器未提供 Web Serial，可离线回放。"].filter(Boolean).join(" · ");
    renderIO(s);
    if (!s) return;
    const sel = el("run");
    if (sel.options.length !== s.runs.length) {
        sel.replaceChildren(...s.runs.map((r, i) => new Option(`${i + 1} · ${r.kind} ${r.config.group ?? ""} ${r.config.case ?? r.config.mode ?? ""}`, i)));
        sel.selectedIndex = s.runs.length - 1;
    }
    const run = s.runs[sel.selectedIndex];
    el("rows").replaceChildren();
    for (const [i, r] of s.runs.entries()) {
        const row = el("rows").insertRow();
        if (run === r) row.className = "selected";
        const f = summary(r);
        const state = r.state === "incomplete" ? "不完整" : r.state === "sampling" ? "进行中" :
            (r.kind === "io" ? ioOutcomes[r.report?.result] : f.overflows ? "完整 · 过载" : "完整");
        for (const cell of [sel.options[i].text, state, f.observed, f.skipped, f.p50_us, f.p99_us, f.max_us,
            f.rx_bytes, f.unique ?? f.echo_ok, f.overflows, f.valid_per_s, f.pc_sent, f.pc_missing, f.work]) {
            row.insertCell().textContent = show(cell);
        }
    }
    const f = run?.report ?? b.devices ?? {};
    el("detail").textContent = `板端 run ${show(run?.config.run)} · 观测核 ${show(f.observer_cpu)} · IRQ 核 ${show(f.isr_cpu)} · 消费核 ${show(f.consumer_cpu)} · 计算核 ${show(f.compute_cpu)} · ${run?.reason ?? "— 表示未报告"}`;
    el("info").textContent = JSON.stringify({ board: b, config: run?.config, report: run?.report, transaction: run?.transaction, rx: run?.rx,
        pc: run && summary(run), host: run?.host, errors: s.errors }, null, 2);
    el("source").textContent = `${s.source} · ${s.size} B · ${s.id} · 最近 100 行`;
    const log = el("log");
    log.textContent = s.tail.join("\n");
    log.scrollTop = log.scrollHeight;
    plot(run);
}

function handle(action) {
    return async (...args) => {
        note = "";
        try { await action(...args); } catch (e) { note = e.message; }
        finally { render(); }
    };
}

el("connect").onclick = handle(async () => {
    opening = true;
    render();
    try {
        const port = await navigator.serial.requestPort();
        await port.open({ baudRate: 115200, bufferSize: 65536 });
        const s = new Session(`USB ${JSON.stringify(port.getInfo())}`);
        try { link = new Link(s, port); } catch (e) { await port.close(); throw e; }
        session = s;
        offline = false;
        ioNote = "";
        ioSelection = undefined;
        el("io-run").replaceChildren();
        el("run").replaceChildren();
        link.done.catch(e => { note = e.message; }).finally(() => { link = null; render(); });
    } finally { opening = false; }
});
el("disconnect").onclick = handle(() => link.disconnect());
const sendCommand = handle(async command => {
    if (command.startsWith("io ")) { ioNote = ""; ioSelection = undefined; }
    try {
        if (!link) throw new Error("请先连接串口");
        await link.send(command);
    }
    catch (e) { if (command.startsWith("io ")) ioNote = e.message; throw e; }
});
for (const button of buttons) button.onclick = () => sendCommand(button.dataset.cmd);
el("command-form").onsubmit = event => {
    event.preventDefault();
    const input = el("command");
    const command = input.value.trim();
    if (!command) return;
    if (link?.allowed(command)) input.value = "";
    return sendCommand(command);
};
el("io-compare").onclick = handle(async () => {
    ioSelection = undefined;
    ioNote = "正在依次运行空载、CPU 和 GDMA；可停止本轮，中止后续对照。";
    try {
        const pending = link.compareIO();
        render();
        const result = await pending;
        ioNote = result.result === "pass" ? "三组对照完成。选一轮查看事务。" :
            `对照在轮次 ${result.run} 中止：${ioOutcomes[result.result]}。`;
        note = ioNote;
    } catch (e) { ioNote = e.message; throw e; }
});
el("io-run").onchange = () => {
    const value = el("io-run").value;
    ioSelection = value === "" ? undefined : session.runs.filter(r => r.kind === "io" && r.report)[Number(value)];
    render();
};
function loadReplay(bytes, name) {
    session = replay(bytes, name);
    offline = true;
    openView("monitor");
    ioNote = "";
    ioSelection = undefined;
    el("run").replaceChildren();
    el("io-run").replaceChildren();
}
const example = globalThis.p4IoExample;
el("io-example").hidden = !example;
el("io-example").onclick = handle(() => loadReplay(new TextEncoder().encode(example.log), example.name));
el("file").onchange = handle(async () => {
    const file = el("file").files[0];
    if (!file || link) return;
    el("file").value = "";
    check(file.size <= 32 * 1024 * 1024, "文件过大");
    const bytes = new Uint8Array(await file.arrayBuffer());
    if (link || opening) return;
    loadReplay(bytes, file.name);
});
el("run").onchange = render;
for (const id of ["json", "raw", "csv", "samples"]) {
    el(id).onclick = handle(() => {
        const s = session;
        const value = id === "json" ? save(s) : id === "raw" ? s.raw.subarray(0, s.size) : csv(s, id === "samples");
        const a = document.createElement("a");
        a.download = `p4-${s.id}.` + ({ json: "json", raw: "log", csv: "csv", samples: "samples.csv" })[id];
        a.href = URL.createObjectURL(new Blob([value]));
        a.click();
        setTimeout(() => URL.revokeObjectURL(a.href), 1000);
    });
}
setInterval(() => { if (link) render(); }, 250);
render();
