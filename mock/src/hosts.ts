// the names the fake Discord stands in for. the sandbox resolves them to it, and its certificate covers them

/** mock service role mapped from a Discord hostname */
export type Service = 'api' | 'gateway' | 'media' | 'uploads' | 'latency' | 'status' | 'updates';

const SERVICES: Record<string, Service> = {
	'discord.com': 'api',
	'canary.discord.com': 'api',
	'ptb.discord.com': 'api',
	'discordapp.com': 'api',
	'gateway.discord.gg': 'gateway',
	'remote-auth-gateway.discord.gg': 'gateway',
	'cdn.discordapp.com': 'media',
	'media.discordapp.net': 'media',
	'images-ext-1.discordapp.net': 'media',
	'images-ext-2.discordapp.net': 'media',
	'discord-attachments-uploads-prd.storage.googleapis.com': 'uploads',
	'latency.discord.media': 'latency',
	'status.discord.com': 'status',
	'updates.discord.com': 'updates',
};

/** hostnames intercepted by the sandbox `/etc/hosts` and TLS certificate */
export const hosts: string[] = Object.keys(SERVICES);

/**
 * maps a `Host` header (with optional port) to its mock service role.
 *
 * @param host request hostname
 * @returns matching service, defaulting to `'api'` for unknown hosts like `127.0.0.1`
 */
export const serviceOf = (host: string): Service => SERVICES[host.replace(/:\d+$/, '')] ?? 'api';

// `node hosts.ts` lists them for the sandbox
if (import.meta.main) {
	console.log(hosts.join(' '));
}
