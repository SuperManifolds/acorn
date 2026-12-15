// how tests talk to the fake Discord while a client runs

import type { Entry } from './traffic.ts';
import type { Age } from './world/types.ts';

/** test client for controlling the mock Discord server over its plain HTTP port */
export interface MockClient {
	/**
	 * calls the mock API as an account.
	 *
	 * @param label account label (username)
	 * @param method HTTP method
	 * @param path path after `/api/v9`
	 * @param body optional JSON request body
	 * @returns parsed JSON reply, or `undefined` on 204
	 * @throws if the account doesn't exist or the API returns a non-2xx status
	 */
	as(label: string, method: string, path: string, body?: object): Promise<any>;
	/**
	 * sends a raw gateway event to an account's client without mutating world state.
	 *
	 * @param label account label
	 * @param event gateway event name
	 * @param data event payload
	 * @returns whether a client is connected for that account
	 */
	dispatch(label: string, event: string, data: object): Promise<boolean>;
	/**
	 * drops an account's gateway connections.
	 *
	 * @param label account label
	 * @param resumable whether the session stays resumable (default true)
	 */
	disconnect(label: string, resumable?: boolean): Promise<void>;
	/**
	 * queues a synthetic response (or hangup if `status` is 0) for matching API requests.
	 *
	 * @param fault match pattern, status, optional body, delay in ms, and repeat count
	 */
	fault(fault: {
		method?: string;
		path: string;
		status: number;
		body?: object;
		delay?: number;
		times?: number;
	}): Promise<void>;
	/**
	 * updates an account's age classification and dispatches `USER_UPDATE`.
	 *
	 * @param label account label
	 * @param age new age classification
	 */
	setAge(label: string, age: Age): Promise<void>;
	/**
	 * checks whether an account has an active gateway connection.
	 *
	 * @param label account label
	 * @returns whether the account is connected
	 */
	isConnected(label: string): Promise<boolean>;
	/**
	 * fetches recorded HTTP and gateway traffic.
	 *
	 * @returns traffic entries in chronological order
	 */
	traffic(): Promise<Entry[]>;
	/**
	 * lists HTTP routes and gateway opcodes that hit the unhandled fallback.
	 *
	 * @returns distinct unhandled route and opcode descriptions
	 */
	unhandled(): Promise<string[]>;
}

/**
 * creates a client for the mock server's plain HTTP control port.
 *
 * @param url base URL of the plain port
 * @returns mock control client
 */
export const connectMock = (url = 'http://127.0.0.1:8099'): MockClient => {
	const get = async (path: string) => (await fetch(`${url}/${path}`)).json() as Promise<any>;
	const post = (path: string, body: object) =>
		fetch(`${url}/${path}`, { method: 'POST', body: JSON.stringify(body) });
	const accounts = () => get('accounts') as Promise<{ label: string; token: string; connected: boolean }[]>;

	return {
		async as(label, method, path, body) {
			const account = (await accounts()).find((a) => a.label === label);
			if (!account) {
				throw new Error(`there's no account named ${label}`);
			}
			const reply = await fetch(`${url}/api/v9${path}`, {
				method,
				headers: { authorization: account.token, 'content-type': 'application/json' },
				...(body && { body: JSON.stringify(body) }),
			});
			const text = await reply.text();
			if (!reply.ok) {
				throw new Error(`${method} ${path} as ${label}: ${reply.status} ${text}`);
			}
			return text ? JSON.parse(text) : undefined;
		},
		async dispatch(label, event, data) {
			return (await post(`dispatch/${label}/${event}`, data)).status === 204;
		},
		async disconnect(label, resumable = true) {
			await post(`disconnect/${label}`, { resumable });
		},
		async fault(fault) {
			await post('faults', fault);
		},
		async setAge(label, age) {
			await fetch(`${url}/accounts/${label}`, { method: 'PATCH', body: JSON.stringify({ age }) });
		},
		async isConnected(label) {
			return (await accounts()).some((account) => account.label === label && account.connected);
		},
		traffic: () => get('traffic'),
		unhandled: () => get('unhandled'),
	};
};
