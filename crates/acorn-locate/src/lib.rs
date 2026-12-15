//! locates hook targets in a Phoenix executable on disk.
//!
//! discovery is structural (relocations, vtables, unwind/function tables) with no build-specific addresses, offsets,
//! or byte patterns. shared by the loader and `acorn check`.

mod arch;
mod binary;
mod format;
mod gateway;
mod transport;

use anyhow::Result;

pub use binary::{Binary, pointer_at};
pub use gateway::Gateway;
pub use transport::Transport;

/// locates both the gateway sink and HTTP transport in a single scan of Phoenix's executable segments.
pub fn locate(binary: &Binary) -> (Result<Gateway>, Result<Transport>) {
	let gateway_anchors = binary.find(gateway::ANCHOR);
	let transport_anchors = binary.find(transport::ANCHOR);
	let mut targets = Vec::with_capacity(gateway_anchors.len() + transport_anchors.len());
	targets.extend_from_slice(&gateway_anchors);
	targets.extend_from_slice(&transport_anchors);

	let mut gateway_sites = Vec::new();
	let mut transport_sites = Vec::new();
	for (site, target) in binary.references(&targets) {
		if gateway_anchors.contains(&target) {
			gateway_sites.push(site);
		}
		if transport_anchors.contains(&target) {
			transport_sites.push(site);
		}
	}
	(
		Gateway::from_sites(binary, !gateway_anchors.is_empty(), &gateway_sites),
		Transport::from_sites(binary, !transport_anchors.is_empty(), &transport_sites),
	)
}
