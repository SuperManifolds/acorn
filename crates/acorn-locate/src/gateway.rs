use anyhow::{Context, Result, ensure};

use crate::Binary;

// panic string inside `SocketSink::start_send`
pub(crate) const ANCHOR: &[u8] = b"assertion failed: this.state.is_none()";
// fallback disambiguator in the gateway connect function boxing `SocketSink`
const ADOPT_ANCHOR: &[u8] = b"gateway connect adopted the early socket";

// `dyn Sink` vtable layout: [drop_in_place, size, align, poll_ready, start_send, poll_flush, poll_close]
const POLL_READY: usize = 24;
const START_SEND: usize = 32;
const POLL_FLUSH: usize = 40;
const POLL_CLOSE: usize = 48;

/// vtable slots for `SocketSink::start_send`.
#[derive(Debug)]
pub struct Gateway {
	/// addresses of vtable entries pointing to `start_send`
	pub slots: Vec<usize>,
	/// address of `SocketSink::start_send`
	pub start_send: usize,
}

impl Gateway {
	/// locates `SocketSink::start_send` by scanning executable segments for references to its panic string.
	///
	/// # Errors
	///
	/// returns an error if the anchor string is missing or doesn't uniquely identify one `Sink` vtable's `start_send`.
	pub fn locate(binary: &Binary) -> Result<Self> {
		let anchors = binary.find(ANCHOR);
		let sites: Vec<_> = binary.references(&anchors).into_iter().map(|(site, _)| site).collect();
		Self::from_sites(binary, !anchors.is_empty(), &sites)
	}

	pub(crate) fn from_sites(binary: &Binary, has_anchor: bool, sites: &[usize]) -> Result<Self> {
		ensure!(has_anchor, "the gateway sink's assertion message is gone");

		let mut users: Vec<_> = sites.iter().filter_map(|&at| binary.function_at(at)).collect();
		users.sort_unstable();
		users.dedup();

		let mut found: Vec<Self> = Vec::new();
		for &(addr, target) in binary.pointers() {
			if users.binary_search(&target).is_err() || !is_sink_start_send(binary, addr) {
				continue;
			}
			match found.iter_mut().find(|gateway| gateway.start_send == target) {
				Some(gateway) => gateway.slots.push(addr),
				None => found.push(Self {
					slots: vec![addr],
					start_send: target,
				}),
			}
		}

		if found.len() > 1 {
			disambiguate(binary, &mut found);
		}
		ensure!(
			found.len() == 1,
			"{} functions look like the gateway sink's",
			found.len()
		);
		found.pop().context("no gateway sink")
	}
}

fn is_sink_start_send(binary: &Binary, addr: usize) -> bool {
	let Some(vtable) = addr.checked_sub(START_SEND) else {
		return false;
	};
	binary.is_vtable_header(vtable)
		&& [POLL_READY, POLL_FLUSH, POLL_CLOSE].into_iter().all(|offset| {
			binary
				.pointer_at(vtable + offset)
				.is_some_and(|method| binary.is_function(method))
		})
}

/// filters candidates to the vtable referenced by the function that adopts the early gateway socket.
fn disambiguate(binary: &Binary, candidates: &mut Vec<Gateway>) {
	let adopt = binary.find(ADOPT_ANCHOR);
	if adopt.is_empty() {
		return;
	}
	let mut openers: Vec<_> = binary
		.references(&adopt)
		.into_iter()
		.filter_map(|(site, _)| binary.function_at(site))
		.collect();
	openers.sort_unstable();
	openers.dedup();

	let vtables: Vec<usize> = candidates
		.iter()
		.flat_map(|candidate| candidate.slots.iter().filter_map(|slot| slot.checked_sub(START_SEND)))
		.collect();
	let mut referenced = Vec::new();
	for opener in openers {
		if let Some(range) = binary.function_range(opener) {
			referenced.extend(
				binary
					.references_in(range, &vtables)
					.into_iter()
					.map(|(_, target)| target),
			);
		}
	}
	candidates.retain(|candidate| {
		candidate
			.slots
			.iter()
			.filter_map(|slot| slot.checked_sub(START_SEND))
			.any(|vtable| referenced.contains(&vtable))
	});
}
