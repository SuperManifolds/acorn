// matches requests to routes, and what a route can answer

import type { Account } from './world/types.ts';
import type { World } from './world/world.ts';

/** context passed to mock API route handlers */
export interface Request {
	world: World;
	me: Account;
	/** matched `:param` path segments */
	params: Record<string, string>;
	query: URLSearchParams;
	/** parsed JSON body, or a multipart form's `payload_json` */
	body: any;
	files: File[];
}

/** explicit HTTP status and optional body returned from a route handler (plain values default to 200/204) */
export class Reply {
	readonly status: number;
	readonly body: unknown;

	/**
	 * creates an explicit HTTP reply.
	 *
	 * @param status HTTP status code
	 * @param body optional JSON response body
	 */
	constructor(status: number, body?: unknown) {
		this.status = status;
		this.body = body;
	}
}

/** Discord-shaped REST API error thrown by route handlers */
export class ApiError extends Error {
	readonly status: number;
	readonly code: number;
	readonly errors: object | undefined;

	/**
	 * creates a Discord API error.
	 *
	 * @param status HTTP status code
	 * @param code Discord JSON error code
	 * @param message error message
	 * @param errors optional validation error tree
	 */
	constructor(status: number, code: number, message: string, errors?: object) {
		super(message);
		this.status = status;
		this.code = code;
		this.errors = errors;
	}
}

/**
 * builds a 403 Missing Access error (code 50001).
 *
 * @returns API error
 */
export const missingAccess = () => new ApiError(403, 50001, 'Missing Access');

/**
 * builds a 403 Missing Permissions error (code 50013).
 *
 * @returns API error
 */
export const missingPermissions = () => new ApiError(403, 50013, 'Missing Permissions');

/**
 * builds a 404 Unknown resource error with its Discord error code.
 *
 * @param what resource kind
 * @returns API error
 */
export const unknown = (
	what: 'Channel' | 'Guild' | 'Invite' | 'Member' | 'Message' | 'Role' | 'User' | 'Emoji',
) => {
	const codes = {
		Channel: 10003,
		Guild: 10004,
		Invite: 10006,
		Member: 10007,
		Message: 10008,
		Role: 10011,
		User: 10013,
		Emoji: 10014,
	};
	return new ApiError(404, codes[what], `Unknown ${what}`);
};

/**
 * builds a 400 Invalid Form Body error (code 50035) for a single field.
 *
 * @param field failing field name
 * @param code Discord validation error code
 * @param message validation error message
 * @returns API error
 */
export const invalidForm = (field: string, code: string, message: string) =>
	new ApiError(400, 50035, 'Invalid Form Body', { [field]: { _errors: [{ code, message }] } });

/** mock API route handler */
export type Handler = (request: Request) => unknown;

type Method = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';

/** path router for mock Discord API endpoints */
export class Router {
	readonly #routes: { method: string; parts: string[]; handler: Handler }[] = [];

	/**
	 * registers a route handler; more literal segments take precedence over `:param` segments.
	 *
	 * @param method HTTP method
	 * @param path route pattern after `/api/v9`, e.g. `/channels/:channel/messages`
	 * @param handler route handler
	 */
	on(method: Method, path: string, handler: Handler): void {
		this.#routes.push({ method, parts: path.split('/').slice(1), handler });
	}

	/**
	 * matches a request method and path to the most specific registered route.
	 *
	 * @param method HTTP method
	 * @param path request path after `/api/v9`
	 * @returns matched handler and decoded path parameters, or `undefined`
	 */
	find(method: string, path: string): { handler: Handler; params: Record<string, string> } | undefined {
		const parts = path.split('/').slice(1);
		const matching = this.#routes.filter(
			(route) =>
				route.method === method &&
				route.parts.length === parts.length &&
				route.parts.every((part, i) => part.startsWith(':') || part === parts[i]),
		);
		const parameters = (route: { parts: string[] }) =>
			route.parts.filter((part) => part.startsWith(':')).length;
		const [route] = matching.toSorted((a, b) => parameters(a) - parameters(b));
		if (!route) {
			return undefined;
		}
		const params: Record<string, string> = {};
		for (const [i, part] of route.parts.entries()) {
			if (part.startsWith(':')) {
				params[part.slice(1)] = decodeURIComponent(parts[i]);
			}
		}
		return { handler: route.handler, params };
	}
}
