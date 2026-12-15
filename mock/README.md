# mock

a fake Discord for testing clients without an account or a network. it plays the API, the gateway
and the CDN, and keeps what happens in memory: a message one person sends is stored and reaches
everyone who can see the channel.

it's built around what Phoenix asks for, and needs only Node.

## use

`test/sandbox.sh` starts it for a real client. it also runs by itself, with only the plain port:

```sh
node mock/src/main.ts --port 8099 --log traffic.ndjson
```

`src/world/seed.ts` has the people, servers and messages it starts with, and the IDs to find them
by. anyone who isn't a bot can sign in, so tests can act as them:

```ts
import { connectMock } from '../mock/src/client.ts';
import * as seed from '../mock/src/world/seed.ts';

const discord = connectMock();
await discord.as('alice', 'POST', `/channels/${seed.SQUARE}/messages`, { content: 'hi' });
```

the plain port takes the same requests as the real API under `/api/v9`, and a few of its own:

| request                         | what it does                                                                                               |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `GET /accounts`                 | lists the accounts with their tokens, and whether a client is connected                                    |
| `PATCH /accounts/<name>`        | changes an account's `age` to `adult`, `teen` or `unknown`                                                 |
| `POST /dispatch/<name>/<event>` | sends an account's client a gateway event, without changing anything                                       |
| `POST /disconnect/<name>`       | drops an account's connections. `resumable: false` ends its session too                                    |
| `POST /faults`                  | answers the next requests to a `path` with another `status` and `body`, after a `delay`. status 0 hangs up |
| `GET /traffic`                  | everything said so far, requests and gateway events both                                                   |
| `GET /unhandled`                | requests and gateway opcodes that nothing here answers                                                     |

## what's in it

- signing in, resuming, presence, member lists, typing, and finding members
- messages with replies, forwards, mentions, files, reactions, pins and read states
- searching, threads, forums, DMs and groups
- servers with channels, roles, permissions, invites, bans and timeouts
- friends, blocking, notes, profiles and settings
- restrictions: hidden, read-only, spoiler and age-restricted channels, age-restricted servers,
  slowmode, locked threads, and media that's a spoiler or flagged as sensitive

## where it differs from Discord

- it enforces age restrictions only in searches, where the API is documented to. elsewhere it's up
  to the client
- every message goes to everyone who can see it. the real gateway leaves out servers a client isn't
  looking at
- calls never connect. joining one only changes who's shown in it
- the shop, quests, billing and other extras answer as if there's nothing there
  (`src/routes/extras.ts`)
- there are no rate limits besides slowmode, bots can't sign in, and signing in by password or QR
  code isn't there

replies are written from [the unofficial docs](https://docs.discord.food), the shapes of a few real
ones, and what Phoenix accepts. so something passing here doesn't prove the real API does the same.

no real client has tried uploads, roles, bans, making invites, or blocking yet. only the tests below
cover those.

## test

```sh
node --test mock/test/*.test.ts     # the fake Discord by itself
mise run tour <folder of a build>   # every screen of a real client
```

`tour` fails if the client asks for something that has no answer or can't read one. run it when
Phoenix updates, and add what it finds.
