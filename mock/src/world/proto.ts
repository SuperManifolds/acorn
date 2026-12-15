// user settings are protobufs which clients change one top-level field at a time. merging them takes the field numbers
// but not their meaning

// splits a protobuf message into raw top-level field slices keyed by field number
const split = (data: Buffer): Map<number, Buffer[]> => {
	const fields = new Map<number, Buffer[]>();
	let at = 0;
	const varint = () => {
		let value = 0n;
		for (let shift = 0n; ; shift += 7n) {
			if (at >= data.length) {
				throw new RangeError('the protobuf ends early');
			}
			const byte = data[at++];
			value |= BigInt(byte & 0x7f) << shift;
			if (byte < 0x80) {
				return Number(value);
			}
		}
	};
	while (at < data.length) {
		const start = at;
		const tag = varint();
		const wire = tag & 7;
		if (wire === 0) {
			varint();
		} else if (wire === 1) {
			at += 8;
		} else if (wire === 2) {
			const length = varint();
			at += length;
		} else if (wire === 5) {
			at += 4;
		} else {
			throw new RangeError(`the protobuf has an unknown wire type ${wire}`);
		}
		if (at > data.length) {
			throw new RangeError('the protobuf ends early');
		}
		const number = Math.floor(tag / 8);
		fields.set(number, [...(fields.get(number) ?? []), data.subarray(start, at)]);
	}
	return fields;
};

/**
 * settings with every notice dismissed, like those for new features, which would cover the UI and take its
 * keyboard focus.
 *
 * @returns a `PreloadedUserSettings` in base64
 */
export const dismissNotices = (): string => {
	// a bit per notice, in field 1 of `user_content`, which is field 4
	const dismissed = Buffer.alloc(127, 0xff);
	const content = Buffer.concat([Buffer.from([0x0a, dismissed.length]), dismissed]);
	return Buffer.concat([Buffer.from([0x22, content.length | 0x80, content.length >> 7]), content]).toString(
		'base64',
	);
};

/**
 * merges top-level protobuf fields from `changes` into `base`.
 *
 * @param base base64-encoded settings protobuf
 * @param changes base64-encoded partial settings protobuf whose top-level fields overwrite `base`
 * @returns merged base64-encoded settings protobuf
 * @throws {RangeError} if either input isn't a valid protobuf wire stream
 */
export const mergeSettings = (base: string, changes: string): string => {
	const fields = split(Buffer.from(base, 'base64'));
	for (const [number, values] of split(Buffer.from(changes, 'base64'))) {
		fields.set(number, values);
	}
	const sorted = [...fields].toSorted(([a], [b]) => a - b);
	return Buffer.concat(sorted.flatMap(([, values]) => values)).toString('base64');
};
