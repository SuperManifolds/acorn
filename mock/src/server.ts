// the fake Discord, over TLS as clients expect it, and a plain port for tests

import * as http from 'node:http';
import * as http2 from 'node:http2';
import type { AddressInfo } from 'node:net';
import type { Duplex } from 'node:stream';
import { setTimeout as sleep } from 'node:timers/promises';
import * as zlib from 'node:zlib';

import { Gateway } from './gateway.ts';
import { serviceOf } from './hosts.ts';
import { serveMedia } from './media.ts';
import { ApiError, Reply, type Request, Router } from './router.ts';
import { channelRoutes } from './routes/channels.ts';
import { extraRoutes } from './routes/extras.ts';
import { guildRoutes } from './routes/guilds.ts';
import { messageRoutes } from './routes/messages.ts';
import { searchRoutes } from './routes/search.ts';
import { userRoutes } from './routes/users.ts';
import { Traffic } from './traffic.ts';
import type { Account } from './world/types.ts';
import type { World } from './world/world.ts';

// supported response encodings, ordered by preference
const ENCODINGS: [name: string, compress: (data: Buffer) => Buffer][] = [
	['zstd', zlib.zstdCompressSync],
	['br', zlib.brotliCompressSync],
	['gzip', zlib.gzipSync],
];

const NOT_FOUND = { message: '404: Not Found', code: 0 };

// injected fault overriding normal route handling
interface Fault {
	method: string;
	/** matches the path after `/api/v9` */
	path: RegExp;
	/** 0 hangs up instead of answering */
	status: number;
	body: unknown;
	/** how long to wait first, in milliseconds */
	delay: number;
	/** how many more times to answer with it */
	times: number;
}

const connections = new WeakMap<object, number>();
let connectionCount = 0;

// records connection ID and raw headers (redacting authorization) for the traffic log
const describe = (req: http.IncomingMessage) => {
	const { stream } = req as unknown as http2.Http2ServerRequest;
	// `socket` is a new object for every HTTP/2 request
	const socket = stream?.session ?? req.socket;
	let connection = connections.get(socket);
	if (connection === undefined) {
		connections.set(socket, (connection = ++connectionCount));
	}
	const headers: [string, string][] = [];
	for (let at = 0; at < req.rawHeaders.length; at += 2) {
		const name = req.rawHeaders[at].toLowerCase();
		headers.push([name, name === 'authorization' ? '' : req.rawHeaders[at + 1]]);
	}
	return { connection, headers };
};

/** configuration for {@link startMock} */
export interface Options {
	world: World;
	/** path to append newline-delimited JSON traffic logs */
	log?: string;
	/** TLS credentials and port; omit to run only the plain control port */
	tls?: { key: Buffer; cert: Buffer; port: number };
	/** plain HTTP control port (0 picks an ephemeral port) */
	port: number;
}

/** running mock Discord server handle */
export interface MockDiscord {
	world: World;
	gateway: Gateway;
	traffic: Traffic;
	/** base URL of the plain HTTP control port */
	url: string;
	/** stops all listeners and destroys open connections */
	close(): void;
}

const readForm = async (type: string, data: Buffer): Promise<{ body: any; files: File[] }> => {
	const form = await new Response(new Uint8Array(data), { headers: { 'content-type': type } }).formData();
	const json = form.get('payload_json');
	const files = [...form.values()].filter((value) => value instanceof File && value !== json) as File[];
	const text = json instanceof File ? await json.text() : json;
	return {
		body: text
			? JSON.parse(text)
			: Object.fromEntries([...form].filter(([, value]) => typeof value === 'string')),
		files,
	};
};

const toBuffer = async (req: http.IncomingMessage) => Buffer.concat(await req.toArray());

/**
 * starts the mock Discord HTTP, HTTP/2, and gateway server.
 *
 * @param options world state, ports, and optional TLS and traffic log configuration
 * @returns handle to the running server once listening
 */
export const startMock = async ({ world, log, tls, port }: Options): Promise<MockDiscord> => {
	const traffic = new Traffic(log);
	const gateway = new Gateway(world, traffic);
	const router = new Router();
	const faults: Fault[] = [];
	for (const add of [userRoutes, channelRoutes, searchRoutes, messageRoutes, extraRoutes]) {
		add(router);
	}
	guildRoutes(router, gateway);

	// #region API

	const answer = async (
		method: string,
		path: string,
		query: URLSearchParams,
		me: Account | undefined,
		type: string,
		data: Buffer,
	): Promise<{ reply: Reply; handled: boolean; body?: unknown }> => {
		let body: any = {};
		let files: File[] = [];
		try {
			if (type.startsWith('multipart/form-data')) {
				({ body, files } = await readForm(type, data));
			} else if (data.length) {
				body = JSON.parse(data.toString());
			}
		} catch {
			return {
				reply: new Reply(400, { message: 'The request body contains invalid JSON.', code: 50109 }),
				handled: true,
			};
		}

		const fault = faults.find((f) => f.times > 0 && f.method === method && f.path.test(path));
		if (fault) {
			fault.times--;
			await sleep(fault.delay);
			return { reply: new Reply(fault.status, fault.body), handled: true, body };
		}
		const route = router.find(method, path);
		if (!route) {
			return { reply: new Reply(404, NOT_FOUND), handled: false, body };
		}
		if (!me) {
			return { reply: new Reply(401, { message: '401: Unauthorized', code: 0 }), handled: true, body };
		}
		try {
			const request: Request = { world, me, params: route.params, query, body, files };
			const result = await route.handler(request);
			const reply = result instanceof Reply ? result : new Reply(result === undefined ? 204 : 200, result);
			return { reply, handled: true, body };
		} catch (error) {
			if (error instanceof ApiError) {
				const { status, code, message, errors } = error;
				return {
					reply: new Reply(status, { message, code, ...(errors && { errors }) }),
					handled: true,
					body,
				};
			}
			console.error(`${method} ${path} failed:`, error);
			return {
				reply: new Reply(500, { message: '500: Internal Server Error', code: 0 }),
				handled: false,
				body,
			};
		}
	};

	const serveApi = async (req: http.IncomingMessage, res: http.ServerResponse, url: URL) => {
		const me = world.accountOf(req.headers.authorization);
		const path = url.pathname.replace(/^\/api(\/v\d+)?/, '');
		const data = await toBuffer(req);
		const type = req.headers['content-type'] ?? '';
		const { reply, handled, body } = await answer(req.method!, path, url.searchParams, me, type, data);
		traffic.add({
			kind: 'http',
			account: me?.label ?? null,
			method: req.method!,
			host: url.hostname,
			path: url.pathname,
			query: url.search,
			...describe(req),
			status: reply.status,
			handled,
			request: data.length ? body : undefined,
			response: reply.body,
		});
		if (reply.status === 0) {
			const { stream } = res as unknown as http2.Http2ServerResponse;
			if (stream) {
				stream.destroy();
			} else {
				res.destroy();
			}
		} else if (reply.body === undefined) {
			res.writeHead(reply.status).end();
		} else {
			const limited = reply.status === 429 && (reply.body as { retry_after?: number }).retry_after;
			const [encoding, compress] =
				ENCODINGS.find(([name]) => req.headers['accept-encoding']?.includes(name)) ?? [];
			const content = Buffer.from(JSON.stringify(reply.body));
			res
				.writeHead(reply.status, {
					'content-type': 'application/json',
					...(encoding && { 'content-encoding': encoding }),
					...(limited && { 'retry-after': String(Math.ceil(limited)) }),
				})
				.end(compress ? compress(content) : content);
		}
	};

	// #endregion

	const serve = async (req: http.IncomingMessage, res: http.ServerResponse) => {
		const url = new URL(req.url!, `https://${req.headers[':authority'] ?? req.headers.host}`);
		const service = serviceOf(url.hostname);
		if (service === 'api' && url.pathname.startsWith('/api/')) {
			await serveApi(req, res, url);
			return;
		}

		let handled = true;
		if (service === 'media') {
			handled = serveMedia(world, url, res);
		} else if (service === 'uploads' && req.method === 'PUT') {
			const filename = url.pathname.split('/').at(-1)!;
			const given = req.headers['content-type'];
			const type = given ?? (filename.endsWith('.png') ? 'image/png' : 'application/octet-stream');
			world.uploads.set(url.pathname, { filename, data: await toBuffer(req), type });
			res.writeHead(200).end();
		} else if (service === 'latency') {
			res
				.writeHead(200, { 'content-type': 'application/json' })
				.end(JSON.stringify([{ region: 'mock', ips: ['127.0.0.1'] }]));
		} else if (service === 'status') {
			const page = { id: 'mock', name: 'Discord', url: 'https://discordstatus.com', time_zone: 'Etc/UTC' };
			res
				.writeHead(200, { 'content-type': 'application/json' })
				.end(JSON.stringify({ page, scheduled_maintenances: [], incidents: [] }));
		} else {
			handled = false;
			res.writeHead(404, { 'content-type': 'application/json' }).end(JSON.stringify(NOT_FOUND));
		}
		req.resume();
		traffic.add({
			kind: 'http',
			account: null,
			method: req.method!,
			host: url.hostname,
			path: url.pathname,
			query: url.search,
			...describe(req),
			status: res.statusCode,
			handled,
		});
	};

	// #region control

	// control endpoints on the plain HTTP port (see mock/README.md)
	const control = async (req: http.IncomingMessage, res: http.ServerResponse) => {
		const url = new URL(req.url!, 'http://127.0.0.1');
		const [, action, label, event] = url.pathname.split('/');
		const json = (status: number, body: unknown) =>
			res.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body));

		if (action === 'api') {
			await serveApi(req, res, url);
			return;
		}
		const data = await toBuffer(req);
		const body = data.length ? JSON.parse(data.toString()) : {};
		const account = world.accountNamed(label);
		if (req.method === 'GET' && action === 'traffic') {
			json(200, traffic.entries);
		} else if (req.method === 'GET' && action === 'unhandled') {
			json(200, traffic.unhandled());
		} else if (req.method === 'GET' && action === 'accounts') {
			json(
				200,
				[...world.accounts.values()].map((a) => ({
					label: a.label,
					id: a.user.id,
					token: a.token,
					connected: gateway.isConnected(a),
				})),
			);
		} else if (req.method === 'PATCH' && account && action === 'accounts') {
			account.age = body.age ?? account.age;
			world.publish('USER_UPDATE', [account], world.showSelf(account));
			res.writeHead(204).end();
		} else if (req.method === 'POST' && action === 'faults') {
			const { method = 'GET', path, status, body: wanted = {}, delay = 0, times = 1 } = body;
			faults.push({ method, path: new RegExp(path), status, body: wanted, delay, times });
			res.writeHead(204).end();
		} else if (
			req.method === 'POST' &&
			account &&
			gateway.isConnected(account) &&
			action === 'dispatch' &&
			event
		) {
			world.deliver(account, event, body);
			res.writeHead(204).end();
		} else if (req.method === 'POST' && account && action === 'disconnect') {
			gateway.disconnect(account, body.resumable ?? true);
			res.writeHead(204).end();
		} else {
			json(404, NOT_FOUND);
		}
	};

	// #endregion

	const safely =
		(handler: typeof serve) =>
		(req: http.IncomingMessage, res: http.ServerResponse): void => {
			handler(req, res).catch((error) => {
				console.error(`${req.method} ${req.url} failed:`, error);
				if (res.headersSent) {
					res.end();
				} else {
					res.writeHead(500).end();
				}
			});
		};

	const plain = http.createServer(safely(control));
	// requests come over HTTP/2, as with Discord, and gateways over HTTP/1.1. Node makes both look alike
	const secure =
		tls &&
		http2.createSecureServer({ key: tls.key, cert: tls.cert, allowHTTP1: true }, (req, res) => {
			safely(serve)(req as unknown as http.IncomingMessage, res as unknown as http.ServerResponse);
		});
	const sessions = new Set<http2.Http2Session>();
	secure?.on('session', (session) => {
		sessions.add(session);
		session.on('close', () => sessions.delete(session));
	});
	for (const server of [plain, secure]) {
		server?.on('upgrade', (req: http.IncomingMessage, stream: Duplex) => {
			stream.on('error', () => stream.destroy());
			// signing in with a QR code uses another gateway, which nothing plays
			if (req.headers.host?.startsWith('remote-auth')) {
				stream.destroy();
			} else {
				gateway.accept(req, stream);
			}
		});
	}

	await new Promise<void>((resolve) => plain.listen(port, '127.0.0.1', resolve));
	if (secure) {
		await new Promise<void>((resolve) => secure.listen(tls.port, '127.0.0.1', resolve));
	}
	return {
		world,
		gateway,
		traffic,
		url: `http://127.0.0.1:${(plain.address() as AddressInfo).port}`,
		close() {
			plain.close();
			plain.closeAllConnections();
			secure?.close();
			for (const session of sessions) {
				session.destroy();
			}
		},
	};
};
