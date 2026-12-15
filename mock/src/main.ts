// runs the fake Discord by itself
//
//   node mock/src/main.ts [--tls <folder with key.pem and cert.pem>] [--tls-port 443] [--port 8099] [--log <file>]

import * as fs from 'node:fs';
import { parseArgs } from 'node:util';

import { startMock } from './server.ts';
import { makeWorld } from './world/seed.ts';

const { values } = parseArgs({
	options: {
		tls: { type: 'string' },
		'tls-port': { type: 'string', default: '443' },
		port: { type: 'string', default: '8099' },
		log: { type: 'string' },
	},
});

const { url } = await startMock({
	world: makeWorld(),
	log: values.log,
	port: Number(values.port),
	...(values.tls && {
		tls: {
			key: fs.readFileSync(`${values.tls}/key.pem`),
			cert: fs.readFileSync(`${values.tls}/cert.pem`),
			port: Number(values['tls-port']),
		},
	}),
});
console.log(`the fake Discord is up, and tests reach it at ${url}`);
