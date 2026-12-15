// tests the fake Discord by itself, with a websocket client and no Phoenix

import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';
import { createZstdDecompress } from 'node:zlib';

import { type MockClient, connectMock } from '../src/client.ts';
import { type MockDiscord, startMock } from '../src/server.ts';
import { murmur3 } from '../src/world/hash.ts';
import { mergeSettings } from '../src/world/proto.ts';
import * as seed from '../src/world/seed.ts';

let mock: MockDiscord;
let discord: MockClient;
let clients: WebSocket[] = [];

beforeEach(async () => {
	mock = await startMock({ world: seed.makeWorld(), port: 0 });
	discord = connectMock(mock.url);
});
afterEach(() => {
	for (const socket of clients) {
		socket.close();
	}
	clients = [];
	mock.close();
});

interface Payload {
	op: number;
	t?: string;
	s?: number;
	d: any;
}

// bare WebSocket gateway test client
const connect = async (query = '') => {
	const socket = new WebSocket(`${mock.url.replace('http', 'ws')}/?v=9&encoding=json${query}`);
	socket.binaryType = 'arraybuffer';
	clients.push(socket);
	const got: Payload[] = [];
	const waiting = new Set<() => void>();
	const add = (text: string) => {
		got.push(JSON.parse(text));
		for (const wake of waiting) {
			wake();
		}
	};
	const zstd = createZstdDecompress();
	let partial = Buffer.alloc(0);
	zstd.on('data', (chunk: Buffer) => {
		// payloads can come out in pieces, and JSON says when one is whole
		partial = Buffer.concat([partial, chunk]);
		try {
			JSON.parse(partial.toString());
		} catch {
			return;
		}
		add(partial.toString());
		partial = Buffer.alloc(0);
	});
	socket.addEventListener('message', ({ data }) => {
		if (typeof data === 'string') {
			add(data);
		} else {
			zstd.write(Buffer.from(data));
		}
	});
	const closed = new Promise<number>((resolve) => {
		socket.addEventListener('close', ({ code }) => resolve(code));
	});

	// resolves with the first buffered or incoming payload matching `passes`
	const next = (what: string, passes: (payload: Payload) => unknown) =>
		new Promise<Payload>((resolve, reject) => {
			const timer = setTimeout(() => reject(new Error(`no ${what}`)), 2_000);
			const look = () => {
				const found = got.find(passes);
				if (found) {
					clearTimeout(timer);
					waiting.delete(look);
					resolve(found);
				}
			};
			waiting.add(look);
			look();
		});
	const event = (t: string, passes: (d: any) => unknown = () => true) =>
		next(t, (payload) => payload.t === t && passes(payload.d)).then((payload) => payload.d);
	const send = (op: number, d: object) => socket.send(JSON.stringify({ op, d }));
	await next('HELLO', ({ op }) => op === 10);
	return { socket, got, closed, next, event, send };
};

const signIn = async (label: string, query = '') => {
	const client = await connect(query);
	client.send(2, { token: mock.world.accountNamed(label)!.token, capabilities: 0, properties: {} });
	const ready = await client.event('READY');
	await client.event('READY_SUPPLEMENTAL');
	return { ...client, ready };
};

// #region gateway

test('signs in with what each account sees', async () => {
	const me = await signIn('me');
	const alt = await signIn('alt');
	assert.equal(me.ready.user.id, seed.ME);
	const names = (ready: any) => ready.guilds.map((guild: any) => guild.properties.name).toSorted();
	assert.deepEqual(names(me.ready), ['Aviary', 'Commons', 'Nightjar', 'zebra']);
	assert.deepEqual(names(alt.ready), ['Burrow', 'Commons', 'Nightjar']);
	assert.ok(
		me.ready.private_channels.some((dm: any) => dm.id === seed.BETWEEN && dm.recipient_ids[0] === seed.ALT),
	);
	assert.ok(
		alt.ready.private_channels.some((dm: any) => dm.id === seed.BETWEEN && dm.recipient_ids[0] === seed.ME),
	);
});

test('hides the names of channels an account cannot see', async () => {
	const { ready } = await signIn('me');
	const { channels } = ready.guilds.find((guild: any) => guild.id === seed.GUILD);
	const named = (id: string) => channels.find((channel: any) => channel.id === id);
	assert.equal(named(seed.HIDDEN).name, '___hidden___');
	assert.ok(named(seed.HIDDEN).flags & (1 << 17));
	for (const [id, name] of [
		[seed.MOD_ONLY, 'mod-only'],
		[seed.MEMBER_ONLY, 'member-only'],
	]) {
		assert.equal(named(id).name, name);
	}
});

test('lets every account into Phoenix', async () => {
	const { ready } = await signIn('me');
	const [assigned] = Object.values<any>(ready.apex_experiments.assignments[1]);
	const [[hash, variant]] = assigned.assignments;
	// the hash is written out because it has to be the one Phoenix computes
	assert.deepEqual([hash, murmur3(seed.PHOENIX_ACCESS), variant], [3746822912, 3746822912, 1]);
});

test('refuses unknown tokens', async () => {
	const client = await connect();
	client.send(2, { token: 'nobody' });
	assert.equal(await client.closed, 4004);
});

test('streams zstd that a decompressor reads', async () => {
	const client = await signIn('me', '&compress=zstd-stream');
	assert.equal(client.ready.user.username, 'me');
	await discord.as('alice', 'POST', `/channels/${seed.DM}/messages`, { content: 'compressed' });
	await client.event('MESSAGE_CREATE', (message) => message.content === 'compressed');
});

test('resumes with what was missed', async () => {
	const before = await signIn('me');
	const { s } = before.got.findLast((payload) => payload.s)!;
	await discord.disconnect('me');
	assert.equal(await before.closed, 4000);
	assert.equal(await discord.isConnected('me'), false);
	await discord.as('alice', 'POST', `/channels/${seed.DM}/messages`, { content: 'missed' });

	const after = await connect();
	const { token } = mock.world.accountNamed('me')!;
	after.send(6, { token, session_id: before.ready.session_id, seq: s });
	await after.event('RESUMED');
	assert.ok(after.got.some(({ t, d }) => t === 'MESSAGE_CREATE' && d.content === 'missed'));

	await discord.disconnect('me', false);
	const late = await connect();
	late.send(6, { token, session_id: before.ready.session_id, seq: s });
	assert.equal((await late.next('INVALID_SESSION', ({ op }) => op === 9)).d, false);
});

test('sends member lists by role and status, and again when they change', async () => {
	const me = await signIn('me');
	me.send(37, { subscriptions: { [seed.GUILD]: { channels: { [seed.GENERAL]: [[0, 99]] } } } });
	const list = await me.event('GUILD_MEMBER_LIST_UPDATE');
	assert.equal(list.id, 'everyone');
	assert.deepEqual(
		list.groups.map((group: any) => group.id),
		[seed.MODS, 'online', 'offline'],
	);
	const [{ items }] = list.ops;
	assert.equal(items[1].member.user.username, 'me');

	mock.gateway.setPresence(mock.world.accountNamed('alice')!, 'dnd', []);
	await me.event('PRESENCE_UPDATE', (d) => d.user.id === seed.ALICE && d.status === 'dnd');
	await me.event('GUILD_MEMBER_LIST_UPDATE', (d) =>
		d.ops[0].items.some((row: any) => row.member?.presence.status === 'dnd'),
	);
});

test('finds members by ID and name', async () => {
	const me = await signIn('me');
	me.send(8, { guild_id: [seed.GUILD], user_ids: [seed.STRANGER, seed.CAROL], nonce: 'ids' });
	const byId = await me.event('GUILD_MEMBERS_CHUNK', (d) => d.nonce === 'ids');
	assert.deepEqual([byId.members[0].user.username, byId.not_found], ['stranger', [seed.CAROL]]);
	me.send(8, { guild_id: seed.GUILD, query: 'al', limit: 10, nonce: 'name' });
	const byName = await me.event('GUILD_MEMBERS_CHUNK', (d) => d.nonce === 'name');
	assert.deepEqual(
		byName.members.map((member: any) => member.user.username),
		['alice'],
	);
});

// #endregion

// #region messages

test('tells everyone who can see a channel about a message, and nobody else', async () => {
	const me = await signIn('me');
	const alt = await signIn('alt');
	const post = (channel: string, content: string) =>
		discord.as('alice', 'POST', `/channels/${channel}/messages`, { content });
	await post(seed.SQUARE, 'everyone');
	for (const client of [me, alt]) {
		const message = await client.event('MESSAGE_CREATE', (d) => d.content === 'everyone');
		assert.deepEqual([message.guild_id, message.author.username], [seed.SHARED_GUILD, 'alice']);
	}

	await post(seed.ALT_ONLY, 'secret');
	await post(seed.SQUARE, 'after');
	await alt.event('MESSAGE_CREATE', (d) => d.content === 'secret');
	await me.event('MESSAGE_CREATE', (d) => d.content === 'after');
	assert.ok(!me.got.some(({ d }) => d?.content === 'secret'));
});

test('sends, replies, edits, reacts, pins and deletes', async () => {
	const me = await signIn('me');
	const path = `/channels/${seed.DM}/messages`;
	const sent = await discord.as('me', 'POST', path, { content: ' hi ', nonce: '1' });
	assert.deepEqual([sent.content, sent.nonce], ['hi', '1']);
	await me.event('MESSAGE_CREATE', (d) => d.nonce === '1');

	const reply = await discord.as('alice', 'POST', path, {
		content: 'hello',
		message_reference: { message_id: sent.id },
	});
	assert.deepEqual([reply.type, reply.referenced_message.id, reply.mentions[0].id], [19, sent.id, seed.ME]);

	const edited = await discord.as('me', 'PATCH', `${path}/${sent.id}`, { content: 'hey' });
	assert.ok(edited.edited_timestamp);
	await assert.rejects(discord.as('alice', 'PATCH', `${path}/${sent.id}`, { content: 'no' }), /50005/);

	await discord.as('alice', 'PUT', `${path}/${sent.id}/reactions/${encodeURIComponent('🌰')}/@me`);
	await me.event('MESSAGE_REACTION_ADD', (d) => d.emoji.name === '🌰' && d.user_id === seed.ALICE);
	const [shown] = (await discord.as('me', 'GET', `${path}?around=${sent.id}&limit=1`)) as any[];
	assert.deepEqual([shown.content, shown.reactions[0].count, shown.reactions[0].me], ['hey', 1, false]);

	await discord.as('me', 'PUT', `${path}/pins/${sent.id}`);
	const pins = await discord.as('me', 'GET', `${path}/pins`);
	assert.equal(pins.items[0].message.id, sent.id);

	await discord.as('me', 'DELETE', `${path}/${sent.id}`);
	await me.event('MESSAGE_DELETE', (d) => d.id === sent.id);
	await assert.rejects(discord.as('me', 'GET', `${path}/${sent.id}`), /10008/);
});

test('counts mentions until they are read', async () => {
	const me = await signIn('me');
	const sent = await discord.as('alice', 'POST', `/channels/${seed.GENERAL}/messages`, {
		content: `<@${seed.ME}>`,
	});
	const state = () => mock.world.accountNamed('me')!.readStates.get(seed.GENERAL)!;
	assert.equal(state().mention_count, 1);
	assert.equal((await discord.as('me', 'GET', '/users/@me/mentions'))[0].id, sent.id);
	await discord.as('me', 'POST', `/channels/${seed.GENERAL}/messages/${sent.id}/ack`, { token: null });
	await me.event('MESSAGE_ACK', (d) => d.message_id === sent.id && d.mention_count === 0);
	assert.equal(state().mention_count, 0);
});

test('pages through messages', async () => {
	const ids = async (query: string) =>
		((await discord.as('me', 'GET', `/channels/${seed.DM}/messages?${query}`)) as any[]).map(
			(m) => m.content,
		);
	assert.deepEqual(await ids('limit=2'), ['dm 70', 'dm 69']);
	assert.deepEqual(await ids(`limit=2&before=${seed.id(9233)}`), ['dm 2', 'dm 1']);
	assert.deepEqual(await ids(`limit=2&after=${seed.id(9231)}`), ['dm 3', 'dm 2']);
	await assert.rejects(ids('limit=101'), /50035/);
});

test('refuses what an account may not do', async () => {
	const post = (label: string, channel: string, content: string) =>
		discord.as(label, 'POST', `/channels/${channel}/messages`, { content });
	await assert.rejects(post('me', seed.HIDDEN, 'hi'), /50001/);
	await assert.rejects(post('me', seed.ALT_DM, 'hi'), /50001/);
	await assert.rejects(post('me', seed.GENERAL, ' '), /50006/);
	await assert.rejects(post('me', seed.GENERAL, 'x'.repeat(2001)), /50035/);
	await assert.rejects(
		discord.as('me', 'DELETE', `/channels/${seed.GENERAL}/messages/${seed.id(9001)}`),
		/50013/,
	);
	assert.deepEqual(await discord.as('me', 'GET', `/channels/${seed.NO_HISTORY}/messages`), []);
});

test('uploads files', async () => {
	const form = new FormData();
	form.set('payload_json', JSON.stringify({ content: 'a file' }));
	form.set('files[0]', new File(['hello'], 'a note.txt', { type: 'text/plain' }));
	const reply = await fetch(`${mock.url}/api/v9/channels/${seed.DM}/messages`, {
		method: 'POST',
		headers: { authorization: mock.world.accountNamed('me')!.token },
		body: form,
	});
	const { attachments, content } = (await reply.json()) as any;
	assert.deepEqual([content, attachments[0].filename, attachments[0].size], ['a file', 'a_note.txt', 5]);
	const { pathname } = new URL(attachments[0].url);
	assert.equal(mock.world.uploads.get(pathname)!.data.toString(), 'hello');
});

test('searches by text and filters', async () => {
	const search = async (query: string) =>
		(await discord.as('me', 'GET', `/guilds/${seed.GUILD}/messages/search?${query}`)).messages.map(
			([message]: any) => message.id,
		);
	assert.deepEqual(await search('content=LINE'), [seed.id(9002)]);
	assert.deepEqual(await search('has=image'), [seed.MEDIA_MESSAGE]);
	assert.deepEqual(await search(`author_id=${seed.STRANGER}`), [seed.id(9004)]);
	const { tabs } = await discord.as('me', 'POST', `/guilds/${seed.GUILD}/messages/search/tabs`, {
		tabs: { messages: { content: 'line' }, files: { has: ['file'] } },
	});
	assert.deepEqual([tabs.messages.total_results, tabs.files.total_results], [1, 1]);
});

// #endregion

// #region restrictions

test('leaves age-restricted channels out of searches, unless an adult asks for them', async () => {
	const search = async (label: string, guild: string, query: string) =>
		(await discord.as(label, 'GET', `/guilds/${guild}/messages/search?content=a&${query}`)).messages.map(
			([message]: any) => message.channel_id,
		);
	assert.ok(!(await search('me', seed.SHARED_GUILD, '')).includes(seed.ADULTS));
	assert.ok((await search('me', seed.SHARED_GUILD, 'include_nsfw=true')).includes(seed.ADULTS));
	for (const age of ['teen', 'unknown'] as const) {
		await discord.setAge('me', age);
		assert.ok(!(await search('me', seed.SHARED_GUILD, 'include_nsfw=true')).includes(seed.ADULTS));
	}
	const found = await discord.as('alt', 'GET', `/guilds/${seed.ADULT_GUILD}/messages/search?content=night`);
	assert.equal(found.total_results, 0);
});

test('tells clients how old their user is', async () => {
	const me = await signIn('me');
	assert.deepEqual([me.ready.user.nsfw_allowed, me.ready.user.age_verification_status], [true, 3]);
	await discord.setAge('me', 'unknown');
	await me.event('USER_UPDATE', (d) => d.nsfw_allowed === null);
	const year = new Date().getFullYear();
	await discord.as('me', 'PATCH', '/users/@me', { date_of_birth: `${year - 15}-01-01` });
	await me.event('USER_UPDATE', (d) => d.nsfw_allowed === false);
	await discord.as('me', 'PATCH', '/users/@me', { date_of_birth: `${year - 30}-01-01` });
	await me.event('USER_UPDATE', (d) => d.nsfw_allowed === true);
});

test('keeps people from sending where they may not', async () => {
	const post = (label: string, channel: string) =>
		discord.as(label, 'POST', `/channels/${channel}/messages`, { content: 'hi' });
	await assert.rejects(post('me', seed.READ_ONLY), /50013/);
	await post('alice', seed.READ_ONLY);
	await assert.rejects(post('me', seed.LOCKED_THREAD), /160005/);

	await post('me', seed.SLOW);
	await assert.rejects(post('me', seed.SLOW), /429.*20016/);
	await post('alt', seed.SLOW);
	await post('alice', seed.SLOW);
	await post('alice', seed.SLOW);

	const until = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
	const member = `/guilds/${seed.SHARED_GUILD}/members/${seed.ME}`;
	await discord.as('alice', 'PATCH', member, { communication_disabled_until: until(5) });
	await assert.rejects(post('me', seed.SQUARE), /50013/);
	assert.ok((await discord.as('me', 'GET', `/channels/${seed.SQUARE}/messages`)).length);
	await discord.as('alice', 'PATCH', member, { communication_disabled_until: until(-5) });
	await post('me', seed.SQUARE);
});

test('scans media when asked', async () => {
	const me = await signIn('me');
	await discord.as('me', 'PATCH', `/channels/${seed.GENERAL}/explicit-media`, {
		message_ids: [seed.MEDIA_MESSAGE],
	});
	const updated = await me.event('MESSAGE_UPDATE', (d) => d.id === seed.MEDIA_MESSAGE);
	assert.ok(updated.attachments.every((attachment: any) => attachment.content_scan_version));
});

// #endregion

// #region everything else

test('makes threads and forum posts', async () => {
	const alice = await signIn('alice');
	const thread = await discord.as(
		'me',
		'POST',
		`/channels/${seed.GENERAL}/messages/${seed.id(9001)}/threads`,
		{
			name: 'new thread',
		},
	);
	assert.equal(thread.id, seed.id(9001));
	await alice.event('THREAD_CREATE', (d) => d.id === thread.id && d.newly_created);

	const post = await discord.as('me', 'POST', `/channels/${seed.FORUM}/threads`, {
		name: 'new post',
		message: { content: 'first' },
	});
	assert.equal(post.message.id, post.id);
	const found = await discord.as('me', 'GET', `/channels/${seed.FORUM}/threads/search?archived=false`);
	assert.deepEqual(
		found.threads.map((t: any) => t.name),
		['new post', 'a post'],
	);
	const old = await discord.as('me', 'GET', `/channels/${seed.GENERAL}/threads/search?archived=true`);
	assert.deepEqual([old.threads.length, old.total_results, old.has_more], [25, 26, true]);
});

test('makes friends and blocks', async () => {
	const alt = await signIn('alt');
	await discord.as('carol', 'POST', '/users/@me/relationships', { username: 'alt' });
	await alt.event('RELATIONSHIP_ADD', (d) => d.id === seed.CAROL && d.type === 3);
	await discord.as('alt', 'PUT', `/users/@me/relationships/${seed.CAROL}`);
	await alt.event('RELATIONSHIP_ADD', (d) => d.id === seed.CAROL && d.type === 1);

	const dm = await discord.as('alt', 'POST', '/users/@me/channels', { recipients: [seed.CAROL] });
	await discord.as('carol', 'PUT', `/users/@me/relationships/${seed.ALT}`, { type: 2 });
	await alt.event('RELATIONSHIP_REMOVE', (d) => d.id === seed.CAROL);
	await assert.rejects(discord.as('alt', 'POST', `/channels/${dm.id}/messages`, { content: 'hi' }), /50007/);
});

test('makes servers that others can join and be removed from', async () => {
	const alt = await signIn('alt');
	const guild = await discord.as('me', 'POST', '/guilds', { name: 'new' });
	const general = (await discord.as('me', 'GET', `/guilds/${guild.id}/channels`)).find(
		(c: any) => c.name === 'general',
	);
	const { code } = await discord.as('me', 'POST', `/channels/${general.id}/invites`, {});
	assert.equal((await discord.as('alt', 'POST', `/invites/${code}`)).new_member, true);
	await alt.event('GUILD_CREATE', (d) => d.id === guild.id);

	const role = await discord.as('me', 'POST', `/guilds/${guild.id}/roles`, { name: 'r', permissions: '8' });
	await assert.rejects(discord.as('alt', 'POST', `/guilds/${guild.id}/channels`, { name: 'x' }), /50013/);
	await discord.as('me', 'PATCH', `/guilds/${guild.id}/members/${seed.ALT}`, { roles: [role.id] });
	assert.equal((await discord.as('alt', 'POST', `/guilds/${guild.id}/channels`, { name: 'x' })).name, 'x');

	await discord.as('me', 'DELETE', `/guilds/${guild.id}/members/${seed.ALT}`);
	await alt.event('GUILD_DELETE', (d) => d.id === guild.id);
});

test('merges settings one top-level field at a time', async () => {
	// field 1 is a varint, and field 2 is bytes
	const base = Buffer.from([0x08, 0x01, 0x12, 0x01, 0x41]).toString('base64');
	const changes = Buffer.from([0x12, 0x01, 0x42]).toString('base64');
	assert.deepEqual([...Buffer.from(mergeSettings(base, changes), 'base64')], [0x08, 0x01, 0x12, 0x01, 0x42]);
	const me = await signIn('me');
	await discord.as('me', 'PATCH', '/users/@me/settings-proto/2', { settings: base });
	await me.event('USER_SETTINGS_PROTO_UPDATE', (d) => d.settings.proto === base);
	assert.equal((await discord.as('me', 'GET', '/users/@me/settings-proto/2')).settings, base);
});

test('reports what it cannot answer, and fails on request', async () => {
	await discord.as('me', 'GET', '/users/@me');
	assert.deepEqual(await discord.unhandled(), []);
	await assert.rejects(discord.as('me', 'GET', `/nothing/${seed.ME}`), /404/);
	assert.deepEqual(await discord.unhandled(), ['GET 127.0.0.1/api/v9/nothing/:id']);

	await discord.fault({ path: '/users/@me$', status: 429, body: { retry_after: 1 } });
	await assert.rejects(discord.as('me', 'GET', '/users/@me'), /429/);
	assert.equal((await discord.as('me', 'GET', '/users/@me')).id, seed.ME);
});

test('keeps tokens out of the traffic', async () => {
	await signIn('me');
	await discord.as('me', 'GET', '/users/@me');
	const traffic = JSON.stringify(await discord.traffic());
	assert.ok(traffic.includes('"account":"me"'));
	assert.ok(!traffic.includes(mock.world.accountNamed('me')!.token));
});

// #endregion
