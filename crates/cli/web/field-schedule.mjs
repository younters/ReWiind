// Schedules host submissions against guest VI cycles without slowing the machine.
export class FieldSchedule {
    constructor(deliver, drop = () => {}) {
        this.deliver = deliver;
        this.drop = drop;
        this.reset();
    }

    reset(mode = this.mode) {
        clearTimeout(this.timer);
        this.mode = mode;
        for (const { field } of this.fields ?? []) this.drop(field);
        this.fields = [];
        this.origin = undefined;
        this.previous = undefined;
    }

    push(field, cycle, hz) {
        if (this.mode !== "guest") {
            this.deliver(field);
            return;
        }
        const now = performance.now();
        if (!this.origin || cycle <= this.previous) {
            this.reset();
            this.origin = { cycle, now };
        }
        this.previous = cycle;
        const due = this.origin.now + (cycle - this.origin.cycle) * 1000 / hz;
        this.fields.push({ field, cycle, due });
        this.flush();
    }

    // Show nothing while the worker checks the commands it just ran for GPU
    // errors. Resume the existing deadline afterwards, before the next field.
    hold() {
        clearTimeout(this.timer);
    }

    resume() {
        if (this.fields.length) this.flush();
    }

    flush() {
        clearTimeout(this.timer);
        const now = performance.now();
        let ready;
        while (this.fields[0]?.due <= now) {
            if (ready) this.drop(ready.field);
            ready = this.fields.shift();
        }
        if (ready) {
            this.deliver(ready.field);
            if (now - ready.due > 100) {
                this.origin = { cycle: ready.cycle, now };
                const late = now - ready.due;
                for (const item of this.fields) item.due += late;
            }
        }
        if (this.fields.length) {
            this.timer = setTimeout(() => this.flush(), Math.max(0, this.fields[0].due - performance.now()));
        }
    }
}
