"use strict";

const linkIoCommand = typeof module === "undefined" ? ioCommand : require("./monitor.js").ioCommand;

// One port owner. Only the reader feeds RX, including while writes are pending.
class Link {
    constructor(session, port, now = () => performance.now(), sleep = ms => new Promise(resolve => setTimeout(resolve, ms))) {
        this.s = session;
        this.port = port;
        this.now = now;
        this.sleep = sleep;
        this.reader = port.readable.getReader();
        this.writer = port.writable.getWriter();
        this.busy = false;
        this.done = this.read();
    }

    async read() {
        try {
            while (!this.s.closed) {
                const { value, done } = await this.reader.read();
                if (done) break;
                if (!this.s.closed) this.s.feed(value);
            }
        } catch (e) {
            this.s.close(e.message);
        } finally {
            this.s.close("disconnected");
            this.reader.releaseLock();
            this.writer.releaseLock();
            await this.port.close();
        }
    }

    async disconnect() {
        if (!this.s.closed) {
            this.s.close("disconnected");
            await this.reader.cancel();
        }
        return this.done;
    }

    async compareIO() {
        if (this.comparing || !this.allowed("io run idle")) throw new Error("无法开始对照");
        const board = this.s.board;
        this.comparing = true;
        try {
            for (const mode of ["idle", "cpu", "gdma"]) {
                if (this.s.board !== board) throw new Error("板端已复位，对照已中止");
                const result = await this.send(`io run ${mode}`, true);
                if (result.result !== "pass") return result;
            }
            return this.s.runs.at(-1).report;
        } finally {
            this.comparing = false;
        }
    }

    allowed(command, fromComparison = false) {
        const b = this.s.board;
        if (this.s.closed) return false;
        const exp = b.devices?.experiment === 1;
        if (command === "exp stop") {
            const r = this.s.active;
            return exp && r?.kind === "exp" && !r.awaitingAck && !r.done && !r.report && !this.stopping;
        }
        if (this.s.active?.kind === "io" && ["status", "stop"].includes(command)) {
            const run = this.s.active;
            return !run.awaitingAck && !run.samples.length && !this.ioControl &&
                (command !== "stop" || !run.stopRequested);
        }
        if (this.busy || this.s.active || (this.comparing && !fromComparison)) return false;
        if (linkIoCommand.test(command + "\n")) return !!b.io && !b.blocked;
        switch (command) {
        case "help": return true;
        case "devices": return !b.bench;
        case "tasks": case "exp status": return exp;
        case "exp export": return exp && !b.sawStart && b.statusRecord?.run > (b.lastRun ?? 0) &&
            ["complete", "incomplete"].includes(b.statusRecord.state);
        case "exp start idle": case "exp start burst": return exp && !b.blocked && b.statusRecord?.state !== "running";
        case "sd info": return !!b.io && !b.blocked;
        case "status": return !!b.status || exp || !!b.io;
        case "stop": case "watch 2": case "timer 3": return !!b.demo;
        case "echo P4": case "preview": return !!(b.echo || b.bench || exp);
        case "idle": case "steady": case "burst": return !!b.bench && !b.blocked;
        default: return !!b.echo && /^echo [^\p{Cc}\p{Zl}\p{Zp}]+$/u.test(command) &&
            new TextEncoder().encode(command).length <= 127;
        }
    }

    async send(command, fromComparison = false) {
        if (!this.allowed(command, fromComparison)) throw new Error("当前不能发送该命令");
        const stop = command === "exp stop";
        const ioControl = this.s.active?.kind === "io" && ["status", "stop"].includes(command);
        if (ioControl) this.ioControl = true;
        else if (stop) this.stopping = true;
        else this.busy = true;
        const s = this.s;
        const board = s.board;
        let run = stop || ioControl ? s.active : null;
        const current = () => !s.closed && s.board === board && s.active === (run ?? null);
        const write = async text => {
            if (!current()) throw new Error("session changed");
            const index = s.events.length;
            s.event("tx", text, this.now());
            if (/^(bench|exp) start /.test(text) || linkIoCommand.test(text)) run = s.active;
            try {
                await this.writer.write(new TextEncoder().encode(text));
            } catch (e) {
                await this.disconnect();
                throw e;
            }
            if (!s.closed) s.event("written", String(index), this.now());
        };
        const wait = async (ready, timeout, message) => {
            const deadline = this.now() + timeout;
            while (!ready()) {
                if (!current()) throw new Error(run?.reason ?? "session changed");
                if (this.now() >= deadline) throw new Error(message);
                await this.sleep(10);
            }
        };
        const echo = (prefix, i) => `echo ${prefix}${String(i).padStart(3, "0")}\r\n`;
        try {
            if (stop) return await write("\nexp stop\n");
            if (ioControl) {
                if (command === "stop") run.stopRequested = true;
                return await write(command + "\n");
            }
            if (linkIoCommand.test(command + "\n")) {
                await write(command + "\n");
                await wait(() => run.started || run.reason, 4000, "I/O START timeout");
                await wait(() => run.report || run.reason, 30000, "等待板端导出 I/O 结果超时");
                if (run.reason) throw new Error(run.reason);
                return run.report;
            }
            if (command === "exp export") {
                const expected = board.statusRecord.run;
                await write("exp export\n");
                await wait(() => s.active || board.lastRun === expected, 15000, "REPORT timeout");
                run = s.runs.at(-1);
                await wait(() => run.ended, 15000, "END timeout");
                return;
            }
            if (command.startsWith("exp start ")) {
                await write(command + "\n");
                await wait(() => !run.awaitingAck, 5000, "START timeout");
                if (run.config.case === "burst") {
                    await this.sleep(200);
                    if (!this.stopping && !run.done) {
                        await write(Array.from({ length: 400 }, (_, i) =>
                            `load ${run.config.run} ${String(i).padStart(3, "0")}\n`).join(""));
                    }
                }
                await wait(() => run.done, 15000, "DONE timeout");
                if (run.config.case === "burst") await write("\n");
                await write("exp export\n");
                await wait(() => run.ended, 15000, "END timeout");
                if (!s.closed && s.board === board && !s.active) {
                    const finished = run;
                    run = null;
                    await write("echo recovered\n");
                    await wait(() => finished.recovered, 5000, "recovery echo timeout");
                }
                return;
            }
            if (command === "preview") {
                for (let i = 0; i < 10; i++) {
                    await write(echo("P", i));
                    await this.sleep(100);
                }
                return;
            }
            if (!["idle", "steady", "burst"].includes(command)) return await write(command + "\n");
            await write(`bench start ${command}\n`);
            await wait(() => !run.awaitingAck, 5000, "start timeout");
            const start = this.now();
            if (command === "steady") {
                for (let i = 0; i < 450; i++) {
                    const delay = start + i * 20 - this.now();
                    if (delay > 0) await this.sleep(delay);
                    if (this.now() - start >= 10000) throw new Error("steady traffic timed out");
                    await write(echo("S", i));
                }
            } else if (command === "burst") {
                await write(Array.from({ length: 400 }, (_, i) => echo("B", i)).join(""));
                await this.sleep(5500);
                // A partial line discarded after overflow must not consume R000.
                await write("\n");
                await this.sleep(300);
                for (let i = 0; i < 20; i++) {
                    await write(echo("R", i));
                    await wait(() => run.recovery.includes(i), 8000, `missing R${i}`);
                }
            }
            await wait(() => this.now() - start >= 10500, 11000, "window timeout");
            await write("bench report\n");
            await wait(() => run.state === "complete", 30000, "report timeout");
        } catch (e) {
            if (!ioControl && run && current()) s.event("abort", e.message);
            throw e;
        } finally {
            if (ioControl) this.ioControl = false;
            else if (!stop) {
                this.busy = false;
                this.stopping = false;
            }
        }
    }
}

if (typeof module !== "undefined") module.exports = Link;
