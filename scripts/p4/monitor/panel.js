"use strict";

const el = id => document.getElementById(id);
const buttons = document.querySelectorAll("[data-cmd]");
let session, link, offline = false, opening = false, note = "";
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
    for (const button of buttons) button.disabled = !link?.allowed(button.dataset.cmd);
    el("legacy").style.display = b.bench ? "flex" : "none";
    for (const id of ["raw", "json", "csv", "samples"]) {
        el(id).disabled = !s || !!active || (id === "csv" && !s.runs.length) ||
            (id === "samples" && !s.runs.some(r => r.samples.length));
    }
    el("board").textContent = [b.firmware, b.transport, b.online && `在线核 ${b.online}`,
        b.devices ? `组 ${b.devices.group} · 实验 ${b.devices.experiment ? "支持" : "不支持"}` :
            b.bench ? `#51 UART 任务 CPU${b.bench.cpu}` : "等待能力记录 · 就绪后用 help / devices 探测",
        b.checks, s && `溢出通知 ${s.overflows}`].filter(Boolean).join(" · ");
    el("alert").textContent = [note, s?.errors.at(-1)?.reason, b.blocked && "本轮异常，重新确认板端状态后重连。",
        !navigator.serial && !offline && "当前浏览器未提供 Web Serial，可离线回放。"].filter(Boolean).join(" · ");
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
        const state = r.state === "incomplete" ? "不完整" : r.state === "sampling" ? "进行中" : f.overflows ? "完整 · 过载" : "完整";
        for (const cell of [sel.options[i].text, state, f.observed, f.skipped, f.p50_us, f.p99_us, f.max_us,
            f.rx_bytes, f.unique ?? f.echo_ok, f.overflows, f.valid_per_s, f.pc_sent, f.pc_missing, f.work]) {
            row.insertCell().textContent = show(cell);
        }
    }
    const f = run?.report ?? b.devices ?? {};
    el("detail").textContent = `板端 run ${show(run?.config.run)} · 观测核 ${show(f.observer_cpu)} · IRQ 核 ${show(f.isr_cpu)} · 消费核 ${show(f.consumer_cpu)} · 计算核 ${show(f.compute_cpu)} · ${run?.reason ?? "— 表示未报告"}`;
    el("info").textContent = JSON.stringify({ board: b, config: run?.config, report: run?.report, rx: run?.rx,
        pc: run && summary(run), host: run?.host, errors: s.errors }, null, 2);
    el("source").textContent = `${s.source} · ${s.size} B · ${s.id} · 最近 100 行`;
    const log = el("log");
    log.textContent = s.tail.join("\n");
    log.scrollTop = log.scrollHeight;
    plot(run);
}

function handle(action) {
    return async () => {
        note = "";
        try { await action(); } catch (e) { note = e.message; }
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
        el("run").replaceChildren();
        link.done.catch(e => { note = e.message; }).finally(() => { link = null; render(); });
    } finally { opening = false; }
});
el("disconnect").onclick = handle(() => link.disconnect());
for (const button of buttons) button.onclick = handle(() => link.send(button.dataset.cmd));
el("file").onchange = handle(async () => {
    const file = el("file").files[0];
    if (!file || link) return;
    el("file").value = "";
    check(file.size <= 32 * 1024 * 1024, "文件过大");
    const bytes = new Uint8Array(await file.arrayBuffer());
    if (link || opening) return;
    session = replay(bytes, file.name);
    offline = true;
    el("run").replaceChildren();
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
