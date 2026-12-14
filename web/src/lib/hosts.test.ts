import { describe, expect, test } from "vitest";
import { FakeSource, item } from "./fakeSource";
import { formatBytes, hostRows } from "./hosts";
import { connectStream } from "./stream";

const GIB = 1024 ** 3;

const sample = (extra: Record<string, unknown> = {}) => ({
	timestamp_ms: Date.UTC(2026, 11, 14, 9, 30),
	cpu_percent: 12.5,
	cores: 4,
	mem_total: 8 * GIB,
	mem_used: GIB,
	mem_available: 7 * GIB,
	disks: [{ mount: "/", total_bytes: 80 * GIB, used_percent: 35 }],
	services: [
		{
			name: "riot-proxy",
			unit: "riot-proxy.service",
			running: true,
			cpu_percent: 1.5,
			mem_current_bytes: 100 * 1024 * 1024,
			disk_bytes: 2 * GIB,
		},
		{
			name: "cron",
			unit: "cron.service",
			running: false,
			cpu_percent: null,
			mem_current_bytes: null,
			disk_bytes: null,
		},
	],
	...extra,
});

const host = (
	name: string,
	extra: Record<string, unknown> = {},
): Record<string, unknown> => ({
	name,
	status: "reporting",
	last_seen_ms: Date.UTC(2026, 11, 14, 9, 30),
	silent_since_ms: null,
	agent: null,
	stats_state: "ok",
	fresh: true,
	sample: sample(),
	firing: [],
	services: [],
	...extra,
});

const hitem = (name: string, body: unknown, extra: { stale?: boolean } = {}) =>
	item("ingest", `host/${name}`, body, { topic: "hosts", ...extra });

function rowsOf(list: ReturnType<typeof item>[]) {
	const src = new FakeSource();
	const s = connectStream("/x", () => src);
	src.emit("snapshot", { items: list });
	return hostRows(s.current().items);
}

describe("formatBytes", () => {
	test("binary units, one decimal, no locale", () => {
		expect(formatBytes(0)).toBe("0 B");
		expect(formatBytes(1023)).toBe("1023 B");
		expect(formatBytes(1024)).toBe("1.0 KiB");
		expect(formatBytes(GIB)).toBe("1.0 GiB");
		expect(formatBytes(80 * GIB)).toBe("80.0 GiB");
		expect(formatBytes(1536 * 1024 ** 2)).toBe("1.5 GiB");
		expect(formatBytes(2048 * GIB)).toBe("2.0 TiB");
		expect(formatBytes(1234567 * GIB)).toMatch(/^1\.2 PiB$/);
	});
});

describe("hostRows", () => {
	test("a reporting host shows CPU, RAM, disk and services as text", () => {
		const [r] = rowsOf([hitem("a", host("a"))]);
		expect(r.stateText).toBe("reporting");
		expect(r.tone).toBe("ok");
		expect(r.lastHeard).toBe("now");
		expect(r.cpu).toBe("12.5%");
		expect(r.ram).toBe("1.0 GiB / 8.0 GiB");
		expect(r.disks).toEqual(["/ 35% of 80.0 GiB"]);
		expect(r.alerts).toBe("none");
		expect(r.services).toEqual([
			{
				name: "riot-proxy",
				stateText: "running",
				tone: "ok",
				cpu: "1.5%",
				ram: "100.0 MiB",
				disk: "2.0 GiB",
			},
			{
				name: "cron",
				stateText: "down",
				tone: "loss",
				cpu: "—",
				ram: "—",
				disk: "—",
			},
		]);
	});

	test("a silent host reads silent with when it was last heard, whatever its stats state", () => {
		for (const stats of ["ok", "failed", "no_samples", "unknown_host"]) {
			const [r] = rowsOf([
				hitem(
					"s",
					host("s", {
						status: "silent",
						stats_state: stats,
						last_seen_ms: Date.UTC(2026, 11, 13, 22, 5),
						silent_since_ms: Date.UTC(2026, 11, 13, 22, 10),
					}),
				),
			]);
			expect(r.stateText).toBe("silent");
			expect(r.tone).toBe("loss");
			expect(r.lastHeard).toBe("2026-12-13 22:05 UTC");
		}
	});

	test("a silent host that was never heard says never", () => {
		const [r] = rowsOf([
			hitem(
				"s",
				host("s", { status: "silent", last_seen_ms: null, sample: null }),
			),
		]);
		expect(r.lastHeard).toBe("never");
	});

	test("the states with no sample have their own fixed text", () => {
		const text = (b: Record<string, unknown>) =>
			rowsOf([hitem("x", host("x", { sample: null, ...b }))])[0];
		expect(
			text({ stats_state: "no_samples", status: "unknown" }),
		).toMatchObject({
			stateText: "no samples yet",
			cpu: "—",
			ram: "—",
			disks: [],
		});
		expect(
			text({ stats_state: "unknown_host", status: "not_listed" }).stateText,
		).toBe("unknown to ingest");
		expect(
			text({ stats_state: "failed", status: "reporting", fresh: false })
				.stateText,
		).toBe("fetch failed (stale)");
		expect(text({ stats_state: "ok", status: "unknown" }).stateText).toBe(
			"not seen yet",
		);
		expect(
			text({
				stats_state: "no_samples",
				status: "unknown",
				last_seen_ms: null,
			}).lastHeard,
		).toBe("never");
	});

	test("a stale item or fresh=false is marked stale and is not 'now'", () => {
		const [a] = rowsOf([hitem("a", host("a"), { stale: true })]);
		expect(a.stateText).toBe("reporting (stale)");
		expect(a.tone).toBe("warn");
		expect(a.lastHeard).toBe("2026-12-14 09:30 UTC");
		const [b] = rowsOf([hitem("b", host("b", { fresh: false }))]);
		expect(b.stateText).toBe("reporting (stale)");
		expect(b.cpu).toBe("12.5%");
	});

	test("firing alerts are counted", () => {
		const f = { rule: "r", scope: "host", metric: "m" };
		const [r] = rowsOf([hitem("a", host("a", { firing: [f, f] }))]);
		expect(r.alerts).toBe("2 firing");
	});

	test("rows are sorted by name and only ingest host items are read", () => {
		const rows = rowsOf([
			hitem("b", host("b")),
			hitem("a", host("a")),
			item("github", "host/zz", host("zz"), { topic: "hosts" }),
			item("ingest", "other/zz", host("zz"), { topic: "hosts" }),
			item("ingest", "host/zz", host("zz"), { topic: "repos" }),
		]);
		expect(rows.map((r) => r.name)).toEqual(["a", "b"]);
	});

	test("malformed bodies are skipped, and bad fields are dropped, not shown", () => {
		const rows = rowsOf([
			hitem("n", null),
			hitem("arr", []),
			hitem("noname", { status: "reporting", stats_state: "ok" }),
			hitem("nostate", { name: "x", status: "reporting" }),
			hitem(
				"odd",
				host("odd", {
					sample: sample({
						cpu_percent: "12",
						mem_used: -1,
						mem_available: Number.NaN,
						disks: [{ mount: 3 }, null, { mount: "/data" }],
						services: [{ running: true }, null, "x"],
					}),
					firing: "yes",
				}),
			),
		]);
		expect(rows).toHaveLength(1);
		const r = rows[0];
		expect(r.cpu).toBe("—");
		expect(r.ram).toBe("—");
		expect(r.disks).toEqual(["/data"]);
		expect(r.services).toEqual([]);
		expect(r.alerts).toBe("none");
	});

	test("markup in a name stays a plain string", () => {
		const [r] = rowsOf([hitem("<b>x</b>", host("<b>x</b>"))]);
		expect(r.name).toBe("<b>x</b>");
	});

	test("used memory is worked out from available when the total is known", () => {
		const [r] = rowsOf([
			hitem(
				"a",
				host("a", {
					sample: sample({ mem_used: null, mem_available: 6 * GIB }),
				}),
			),
		]);
		expect(r.ram).toBe("2.0 GiB / 8.0 GiB");
	});
});
