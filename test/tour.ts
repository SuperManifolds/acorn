// clicks through a real client to find what the fake Discord can't answer, or answers in a way the client can't read.
// run it when Phoenix updates or mock/ changes. what each step showed is left in the work folder

import assert from 'node:assert/strict';
import * as fs from 'node:fs';
import { setTimeout as sleep } from 'node:timers/promises';

import { connectMock } from '../mock/src/client.ts';
import * as seed from '../mock/src/world/seed.ts';

import { type Want, openUi } from './ui.ts';

const ui = openUi();
const discord = connectMock();

let steps = 0;
const failed: string[] = [];
const step = async (name: string, act: () => Promise<unknown>) => {
	try {
		await act();
		console.log(`ok    ${name}`);
	} catch (error) {
		failed.push(name);
		console.log(`FAIL  ${name}: ${String(error).split('\n')[0]}`);
	}
	// let what it opened load
	await sleep(1_200);
	const file = `tour-${String(steps++).padStart(2, '0')}.txt`;
	fs.writeFileSync(`${process.env.HOME}/${file}`, `${name}\n${await ui.print()}\n`);
};
const open = (role: string, name: string, shows: Want = {}) =>
	step(name, async () => {
		await ui.click({ role, name });
		await ui.see(shows);
	});
const say = (content: string, channel = seed.GENERAL) =>
	discord.as('alice', 'POST', `/channels/${channel}/messages`, { content });

await step('the app loads', () => ui.see({ role: 'landmark', name: 'Servers sidebar' }, 30_000));
await sleep(3_000);

// #region pages

await step('a friend request arrives', async () => {
	await discord.as('stranger', 'POST', '/users/@me/relationships', { username: 'me' });
	await ui.click({ role: 'page tab', name: 'Pending' });
	await ui.see({ name: 'stranger' });
});
await open('page tab', 'All', { name: 'Al' });
await open('button', 'Inbox', { role: 'dialog', name: 'Inbox' });
await ui.press('Escape');
for (const page of ['Nitro', 'Shop', 'Quests']) {
	await open('link', page);
}
await open('tree item', 'Discover');
await open('tree item', 'Direct Messages');
await open('link', 'Al (direct message)', { name: 'dm 70' });

// #endregion

// #region a server, and changes to it

await open('tree item', 'Aviary', { role: 'landmark', name: 'Aviary (server)' });
await open('link', 'general', { role: 'paragraph', name: 'forwarded text' });
await open('button', 'Show Member List', { role: 'list', name: 'Members' });
await open('button', 'stranger', { role: 'dialog', name: "stranger's profile" });
await ui.press('Escape');
await open('button', 'Threads', { name: 'side talk' });
await ui.press('Escape');
await open('button', 'Pinned Messages');
await ui.press('Escape');

await step('typing and sending', async () => {
	await ui.type('sent from the client');
	await ui.press('Return');
	await ui.see({ role: 'paragraph', name: 'sent from the client' });
	const [last] = await discord.as('alice', 'GET', `/channels/${seed.GENERAL}/messages?limit=1`);
	assert.deepEqual([last.content, last.author.username], ['sent from the client', 'me']);
});
await step('editing, reacting and deleting', async () => {
	const { id } = await say('before');
	const path = `/channels/${seed.GENERAL}/messages/${id}`;
	await ui.see({ name: 'before' });
	await discord.as('alice', 'PUT', `${path}/reactions/${encodeURIComponent('🌰')}/@me`);
	await discord.as('alice', 'PATCH', path, { content: 'changed' });
	await ui.see({ role: 'paragraph', name: 'changed' });
	await discord.as('alice', 'DELETE', path);
	await sleep(500);
	assert.ok(!(await ui.has({ role: 'paragraph', name: 'changed' })));
});
await step('resuming a dropped connection', async () => {
	await discord.disconnect('me');
	await say('while away');
	await ui.see({ name: 'while away' }, 20_000);
});
await step('signing in again after a dropped connection', async () => {
	await discord.disconnect('me', false);
	await say('before signing in');
	await ui.see({ name: 'before signing in' }, 20_000);
});
await step('searching', async () => {
	await ui.press('Control', 'f');
	await sleep(500);
	await ui.type('line one');
	await ui.press('Return');
	await ui.see({ name: '1 Result' });
});
await step('renaming a channel', async () => {
	await discord.as('alice', 'PATCH', `/channels/${seed.GENERAL}`, { name: 'renamed' });
	await ui.see({ role: 'link', name: 'renamed' });
});
await open('link', 'forum', { role: 'button', name: 'Post a post' });
await open('button', 'Post a post', { name: 'a comment' });

await step('joining a server', async () => {
	const guild = await discord.as('alice', 'POST', '/guilds', { name: 'Fresh' });
	const channels = await discord.as('alice', 'GET', `/guilds/${guild.id}/channels`);
	const { id } = channels.find((channel: { name: string }) => channel.name === 'general');
	const { code } = await discord.as('alice', 'POST', `/channels/${id}/invites`, {});
	await discord.as('me', 'POST', `/invites/${code}`);
	await ui.click({ role: 'tree item', name: 'Fresh' });
	await ui.see({ role: 'landmark', name: 'Fresh (server)' });
});
await step('being mentioned', async () => {
	await say(`hey <@${seed.ME}>`, seed.SQUARE);
	await ui.see({ name: '1 mention' });
});
await open('tree item', '1 mention, Commons', { role: 'landmark', name: 'Commons (server)' });
await open('button', 'porch', { role: 'link', name: 'porch / Commons' });

// #endregion

// #region what not everyone gets to see or do

await step('an age-restricted channel, as an adult', async () => {
	await ui.click({ role: 'link', name: 'adults (text channel), age-restricted' });
	await ui.see({ id: 'age-gate-nsfw_channel_verified' });
	assert.ok(!(await ui.has({ name: 'for adults' })));
	await ui.click({ role: 'button', name: 'Continue' });
	await ui.see({ role: 'paragraph', name: 'for adults' });
});
await step('an age-restricted server, as an adult', async () => {
	await ui.click({ role: 'tree item', name: 'Nightjar' });
	await ui.see({ role: 'panel', name: 'Age-Restricted Server' });
});
for (const age of ['teen', 'unknown'] as const) {
	await step(`age-restricted places, with an age that is ${age}`, async () => {
		await discord.setAge('me', age);
		await ui.click({ role: 'tree item', name: 'Commons' });
		await ui.click({ role: 'link', name: 'adults (text channel), age-restricted' });
		await ui.see({ role: 'panel', id: 'age-gate-nsfw_channel_underage' });
		assert.ok(!(await ui.has({ name: 'for adults' })));
		await ui.click({ role: 'tree item', name: 'Nightjar' });
		await ui.see({ role: 'panel', name: 'You do not have access to this age-restricted server' });
		assert.ok(!(await ui.has({ name: 'good night' })));
	});
}
await ui.click({ role: 'tree item', name: 'Commons' });
await step('an age-restricted voice channel, as a teen', async () => {
	await discord.setAge('me', 'teen');
	await ui.click({ role: 'button', name: 'adults-voice' });
	await ui.see({ role: 'frame', name: 'adults-voice' });
	await ui.see({ role: 'panel', id: 'age-gate-nsfw_channel_underage' });
	assert.ok(!(await ui.has({ role: 'link', name: 'adults-voice / Commons' })));
});
await step('sensitive media, as a teen', async () => {
	await discord.setAge('me', 'teen');
	await ui.click({ role: 'link', name: 'square' });
	await ui.see({ name: 'Content Warning' });
});
await step('sensitive media, as an adult', async () => {
	await discord.setAge('me', 'adult');
	// what's on screen stays blurred until it's opened again
	await ui.click({ role: 'link', name: 'read-only' });
	await ui.see({ role: 'paragraph', name: 'an announcement' });
	await ui.click({ role: 'link', name: 'square' });
	await ui.see({ role: 'paragraph', name: 'some Spoiler words' });
	await ui.see({ role: 'button', name: 'Image' });
	assert.ok(!(await ui.has({ name: 'Content Warning' })));
});
await step('a spoiler channel', async () => {
	await ui.click({ role: 'link', name: 'spoilers' });
	await ui.see({ name: 'This channel may contain spoilers' });
	await ui.click({ role: 'button', name: 'Continue' });
	await ui.see({ role: 'paragraph', name: 'the bird did it' });
});
await open('link', 'read-only', { role: 'entry', name: 'You do not have permission to send messages' });
await step('a channel with slowmode', async () => {
	await ui.click({ role: 'link', name: 'slow' });
	await ui.see({ name: 'Slowmode is enabled' });
	await ui.type('one');
	await ui.press('Return');
	await ui.see({ role: 'paragraph', name: 'one' });
	await assert.rejects(
		discord.as('me', 'POST', `/channels/${seed.SLOW}/messages`, { content: 'two' }),
		/20016/,
	);
});
await step('being in timeout', async () => {
	const member = `/guilds/${seed.SHARED_GUILD}/members/${seed.ME}`;
	const until = new Date(Date.now() + 3_600_000).toISOString();
	await ui.click({ role: 'link', name: 'square' });
	await discord.as('alice', 'PATCH', member, { communication_disabled_until: until });
	await ui.see({ role: 'heading', name: 'Timed Out' });
	await discord.as('alice', 'PATCH', member, { communication_disabled_until: null });
	await ui.see({ role: 'entry', name: 'Message #square' });
});

// #endregion

// #region settings

await step('User Settings', async () => {
	await ui.click({ role: 'button', name: 'User Settings' });
	await ui.see({ role: 'landmark', name: 'Settings pages' });
});
for (const page of [
	'Account Standing',
	'Family Center',
	'Data & Privacy',
	'Notifications',
	'Subscriptions',
	'Billing',
]) {
	await open('link', page);
}

// #endregion

// client log lines indicating a decode failure or missing mock hostname
const complaints = fs
	.readFileSync(process.env.CLIENT_LOG!, 'utf8')
	.split('\n')
	// it downloads this codec from Cisco
	.filter((line) => !line.includes('openh264'))
	.filter((line) =>
		/decode (failed|skipped)|missing field|invalid type|didn't (apply|decode)|dns error/.test(line),
	);
const unhandled = await discord.unhandled();
console.log([...complaints, ...unhandled.map((what) => `nothing answers ${what}`)].join('\n'));
ui.close();
assert.deepEqual(
	{ failed, complaints: complaints.length, unhandled },
	{ failed: [], complaints: 0, unhandled: [] },
);
console.log('PASS');
process.exit(0);
