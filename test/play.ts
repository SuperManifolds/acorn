// opens a prompt to poke at a running client and the fake Discord, for `mise run play`

import { start } from 'node:repl';

import { connectMock } from '../mock/src/client.ts';
import * as seed from '../mock/src/world/seed.ts';

import { openUi } from './ui.ts';

const ui = openUi();
console.log(`
try:  await discord.as('alice', 'POST', \`/channels/\${seed.SQUARE}/messages\`, { content: 'hi' })
      await discord.unhandled()
      console.log(await ui.print())
.exit closes the client too
`);
const prompt = start('> ');
Object.assign(prompt.context, { discord: connectMock(), seed, ui });
prompt.on('exit', () => {
	ui.close();
	process.exit(0);
});
