// Discord's CDN and media proxy. pictures nobody uploaded are a plain color

import { createHash } from 'node:crypto';
import type { ServerResponse } from 'node:http';
import { crc32, deflateSync } from 'node:zlib';

import type { World } from './world/world.ts';

const chunk = (type: string, data: Buffer): Buffer => {
	const named = Buffer.concat([Buffer.from(type), data]);
	const out = Buffer.alloc(named.length + 8);
	out.writeUInt32BE(data.length, 0);
	named.copy(out, 4);
	out.writeUInt32BE(crc32(named), named.length + 4);
	return out;
};

/**
 * generates a solid-color paletted PNG whose color is derived from `seed`.
 *
 * @param seed input hashed to pick the RGB palette entry
 * @param width image width in pixels
 * @param height image height in pixels
 * @returns encoded PNG buffer
 */
export const picture = (seed: string, width: number, height: number): Buffer => {
	const header = Buffer.alloc(13);
	header.writeUInt32BE(width, 0);
	header.writeUInt32BE(height, 4);
	// 8 bits per channel, with a palette
	header[8] = 8;
	header[9] = 3;
	// a row is its filter, which is none, and then a palette index per pixel
	const rows = Buffer.alloc((width + 1) * height);
	return Buffer.concat([
		Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
		chunk('IHDR', header),
		chunk('PLTE', createHash('sha256').update(seed).digest().subarray(0, 3)),
		chunk('IDAT', deflateSync(rows)),
		chunk('IEND', Buffer.alloc(0)),
	]);
};

const DATA: Record<string, [type: string, body: string]> = {
	'/detectables/games-v1.json': ['application/json', '[]'],
	'/detectables/non-games-v1.json': ['application/json', '[]'],
	'/changelogs/config_0.json': ['application/json', '{}'],
	'/bad-domains/current_revision.txt': ['text/plain', '1'],
	'/bad-domains/updated_hashes.json': ['application/json', '[]'],
};

/**
 * serves mock CDN assets, uploaded attachments, and synthetic media proxy responses.
 *
 * @param world mock world holding uploaded files
 * @param url requested CDN URL
 * @param res HTTP response to write to
 * @returns whether the request should be counted as handled
 */
export const serveMedia = (world: World, url: URL, res: ServerResponse): boolean => {
	const { pathname, searchParams } = url;
	const upload = world.uploads.get(pathname);
	if (upload) {
		res.writeHead(200, { 'content-type': upload.type }).end(upload.data);
		return true;
	}
	const data = DATA[pathname];
	if (data) {
		res.writeHead(200, { 'content-type': data[0] }).end(data[1]);
		return true;
	}

	// a proxy that misbehaves, for what fetches pictures
	if (pathname.endsWith('/redirect.png')) {
		res.writeHead(302, { location: 'https://example.com/internal' }).end();
		return true;
	}
	if (pathname.endsWith('/html.png')) {
		res.writeHead(200, { 'content-type': 'text/html' }).end('<p>');
		return true;
	}

	if (/^\/stickers\/\d+\.json$/.test(pathname)) {
		// a Lottie animation of nothing
		const empty = { v: '5.5.7', fr: 30, ip: 0, op: 30, w: 160, h: 160, ddd: 0, assets: [], layers: [] };
		res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(empty));
		return true;
	}

	const size = (name: string) => {
		const asked = Number(searchParams.get(name) ?? searchParams.get('size') ?? 128);
		return Number.isInteger(asked) && asked > 0 ? Math.min(asked, 1024) : 128;
	};
	if (/\.(png|webp|jpe?g|gif|avif)$/.test(pathname)) {
		res.writeHead(200, { 'content-type': 'image/png' }).end(picture(pathname, size('width'), size('height')));
		return true;
	}
	if (pathname.endsWith('.svg')) {
		res
			.writeHead(200, { 'content-type': 'image/svg+xml' })
			.end(
				'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><rect width="1" height="1" fill="#888"/></svg>',
			);
		return true;
	}
	if (/^\/attachments\/.*\.(mp4|txt)$/.test(pathname)) {
		const type = pathname.endsWith('.mp4') ? 'video/mp4' : 'text/plain';
		res.writeHead(200, { 'content-type': type }).end('mock');
		return true;
	}
	res.writeHead(404).end();
	// animations of Discord's own, which it can do without
	return pathname.startsWith('/assets/content/');
};
