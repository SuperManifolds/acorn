use anyhow::{Context, Result, ensure};

use crate::Binary;

// error string unique to `ReqwestTransport::send` (and callers it inlines into)
pub(crate) const ANCHOR: &[u8] = b"a host file body needs the host's transport";

// Rust vtable layout: [drop_in_place, size, align, first_method]
const FIRST_METHOD: usize = 24;

/// vtable slots for `ReqwestTransport::send`.
#[derive(Debug)]
pub struct Transport {
	/// addresses of vtable entries pointing to `send`
	pub slots: Vec<usize>,
	/// address of `ReqwestTransport::send`
	pub send: usize,
}

impl Transport {
	/// locates `ReqwestTransport::send` by scanning executable segments for references to its error string.
	///
	/// # Errors
	///
	/// returns an error if the anchor string is missing or doesn't uniquely identify one vtable first method.
	pub fn locate(binary: &Binary) -> Result<Self> {
		let anchors = binary.find(ANCHOR);
		let sites: Vec<_> = binary.references(&anchors).into_iter().map(|(site, _)| site).collect();
		Self::from_sites(binary, !anchors.is_empty(), &sites)
	}

	pub(crate) fn from_sites(binary: &Binary, has_anchor: bool, sites: &[usize]) -> Result<Self> {
		ensure!(has_anchor, "the transport's error message is gone");

		let mut users: Vec<_> = sites.iter().filter_map(|&at| binary.function_at(at)).collect();
		users.sort_unstable();
		users.dedup();

		let mut found: Vec<Self> = Vec::new();
		for &(addr, target) in binary.pointers() {
			if users.binary_search(&target).is_err() || !is_first_method(binary, addr) {
				continue;
			}
			match found.iter_mut().find(|transport| transport.send == target) {
				Some(transport) => transport.slots.push(addr),
				None => found.push(Self {
					slots: vec![addr],
					send: target,
				}),
			}
		}
		ensure!(found.len() == 1, "{} functions look like the transport's", found.len());
		found.pop().context("no transport")
	}
}

fn is_first_method(binary: &Binary, addr: usize) -> bool {
	addr.checked_sub(FIRST_METHOD)
		.is_some_and(|vtable| binary.is_vtable_header(vtable))
}
