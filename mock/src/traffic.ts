// a record of everything clients and the fake Discord say to each other

import * as fs from 'node:fs';

/** recorded HTTP request and response */
export interface HttpEntry {
	kind: 'http';
	/** who asked, by username */
	account: string | null;
	method: string;
	host: string;
	path: string;
	query: string;
	/** which of the client's connections it came over */
	connection: number;
	/** headers in the order they came, without what's in `authorization` */
	headers: [name: string, value: string][];
	/** 0 if the fake Discord hung up instead of answering */
	status: number;
	/** whether a route answered, rather than the fallback */
	handled: boolean;
	request?: unknown;
	response?: unknown;
}

/** recorded gateway frame */
export interface GatewayEntry {
	kind: 'gateway';
	direction: 'sent' | 'received';
	account: string | null;
	op: number;
	event?: string;
	handled: boolean;
	data?: unknown;
}

/** timestamped traffic log entry */
export type Entry = { at: string } & (HttpEntry | GatewayEntry);

// ring-buffer capacity for `GET /traffic`
const KEPT = 5_000;
// client telemetry endpoints whose bulky request bodies are omitted from logs
const NOISE = /\/(science|metrics(\/v2)?|track)$/;

/** in-memory ring buffer and optional NDJSON writer for mock traffic */
export class Traffic {
	readonly entries: Entry[] = [];
	#file: number | undefined;

	/**
	 * creates a traffic recorder.
	 *
	 * @param path optional file path to append NDJSON entries to
	 */
	constructor(path?: string) {
		this.#file = path === undefined ? undefined : fs.openSync(path, 'a');
	}

	/**
	 * records a traffic entry.
	 *
	 * @param entry HTTP or gateway event to log
	 */
	add(entry: HttpEntry | GatewayEntry): void {
		if (entry.kind === 'http' && NOISE.test(entry.path)) {
			entry = { ...entry, request: undefined };
		}
		const dated = { at: new Date().toISOString(), ...entry };
		this.entries.push(dated);
		if (this.entries.length > KEPT) {
			this.entries.shift();
		}
		if (this.#file !== undefined) {
			fs.writeSync(this.#file, `${JSON.stringify(dated)}\n`);
		}
	}

	/**
	 * lists distinct unhandled HTTP routes and gateway opcodes observed so far.
	 *
	 * @returns sorted descriptions, e.g. `GET discord.com/api/v9/users/:id/widgets`
	 */
	unhandled(): string[] {
		const found = new Set<string>();
		for (const entry of this.entries) {
			if (!entry.handled) {
				found.add(
					entry.kind === 'http'
						? `${entry.method} ${entry.host}${entry.path.replace(/\/\d{15,}/g, '/:id')}`
						: `gateway opcode ${entry.op}`,
				);
			}
		}
		return [...found].toSorted();
	}
}
