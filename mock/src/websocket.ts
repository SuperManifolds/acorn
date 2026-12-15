// the server's half of a websocket, with the compression Discord's gateway uses

import { createHash } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import type { Duplex } from 'node:stream';

// maximum uncompressed block sizes for zstd and stored deflate blocks
const ZSTD_BLOCK = 128 << 10;
const DEFLATE_BLOCK = 0xffff;

/** gateway transport compression mode */
export type Compression = 'none' | 'zstd-stream' | 'zlib-stream';

// wraps each payload as raw/stored blocks in a single stream, avoiding stateful compressors and reordering
const makeStream = (compression: Compression) => {
	let opened = false;
	return (data: Buffer): Buffer => {
		const parts: Buffer[] = [];
		if (compression === 'zstd-stream') {
			if (!opened) {
				// magic, a header without a size, and a 2 MiB window
				parts.push(Buffer.from([0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58]));
			}
			for (let at = 0; at < data.length; at += ZSTD_BLOCK) {
				const block = data.subarray(at, at + ZSTD_BLOCK);
				const head = Buffer.alloc(3);
				head.writeUIntLE(block.length << 3, 0, 3);
				parts.push(head, block);
			}
		} else {
			if (!opened) {
				parts.push(Buffer.from([0x78, 0x01]));
			}
			for (let at = 0; at < data.length; at += DEFLATE_BLOCK) {
				const block = data.subarray(at, at + DEFLATE_BLOCK);
				const head = Buffer.alloc(5);
				head.writeUInt16LE(block.length, 1);
				head.writeUInt16LE(block.length ^ 0xffff, 3);
				parts.push(head, block);
			}
			// an empty block, which marks where a payload ends
			parts.push(Buffer.from([0x00, 0x00, 0x00, 0xff, 0xff]));
		}
		opened = true;
		return Buffer.concat(parts);
	};
};

const frame = (opcode: number, body: Buffer): Buffer => {
	let head: Buffer;
	if (body.length < 126) {
		head = Buffer.from([0, body.length]);
	} else if (body.length < 1 << 16) {
		head = Buffer.from([0, 126, 0, 0]);
		head.writeUInt16BE(body.length, 2);
	} else {
		head = Buffer.alloc(10);
		head[1] = 127;
		head.writeBigUInt64BE(BigInt(body.length), 2);
	}
	head[0] = 0x80 | opcode;
	return Buffer.concat([head, body]);
};

/** server-side gateway WebSocket handle */
export interface Socket {
	/**
	 * serializes and sends a JSON gateway payload.
	 *
	 * @param payload JSON-serializable gateway object
	 */
	send(payload: object): void;
	/**
	 * sends a close frame and ends the stream.
	 *
	 * @param code WebSocket or Discord gateway close code
	 * @param reason optional close reason
	 */
	close(code: number, reason?: string): void;
}

/**
 * completes a WebSocket handshake and starts reading client frames.
 *
 * @param req HTTP upgrade request
 * @param stream underlying socket stream
 * @param compression negotiated gateway stream compression
 * @param onMessage called with each complete client message
 * @param onClose called once when the socket closes, with the client's close code if provided
 * @returns handle for sending frames and closing the socket
 */
export const acceptWebSocket = (
	req: IncomingMessage,
	stream: Duplex,
	compression: Compression,
	onMessage: (data: Buffer) => void,
	onClose: (code: number | undefined) => void,
): Socket => {
	const accept = createHash('sha1')
		.update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
		.digest('base64');
	stream.write(
		`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
	);

	const compress = compression === 'none' ? undefined : makeStream(compression);
	let closed = false;
	const finish = (code?: number) => {
		if (!closed) {
			closed = true;
			onClose(code);
		}
		stream.end();
	};

	let buffer = Buffer.alloc(0);
	let fragments: Buffer[] = [];
	stream.on('data', (chunk: Buffer) => {
		buffer = Buffer.concat([buffer, chunk]);
		while (buffer.length >= 2) {
			let length = buffer[1] & 0x7f;
			let at = 2;
			if (length === 126) {
				if (buffer.length < 4) {
					return;
				}
				length = buffer.readUInt16BE(2);
				at = 4;
			} else if (length === 127) {
				if (buffer.length < 10) {
					return;
				}
				length = Number(buffer.readBigUInt64BE(2));
				at = 10;
			}
			if (buffer.length < at + 4 + length) {
				return;
			}
			const mask = buffer.subarray(at, at + 4);
			const body = Buffer.from(buffer.subarray(at + 4, at + 4 + length));
			for (let i = 0; i < body.length; i++) {
				body[i] ^= mask[i & 3];
			}
			const last = (buffer[0] & 0x80) !== 0;
			const opcode = buffer[0] & 0x0f;
			buffer = buffer.subarray(at + 4 + length);

			if (opcode === 8) {
				finish(body.length >= 2 ? body.readUInt16BE(0) : undefined);
				return;
			}
			if (opcode === 9) {
				stream.write(frame(10, body));
			} else if (opcode <= 2) {
				fragments.push(body);
				if (last) {
					const whole = Buffer.concat(fragments);
					fragments = [];
					onMessage(whole);
				}
			}
		}
	});
	stream.on('error', () => stream.destroy());
	stream.on('close', () => finish());

	return {
		send(payload) {
			if (!closed) {
				const json = Buffer.from(JSON.stringify(payload));
				stream.write(compress ? frame(2, compress(json)) : frame(1, json));
			}
		},
		close(code, reason = '') {
			if (!closed) {
				const body = Buffer.alloc(2 + Buffer.byteLength(reason));
				body.writeUInt16BE(code, 0);
				body.write(reason, 2);
				stream.write(frame(8, body));
				finish(code);
			}
		},
	};
};
