//! Room codes, peer identifiers, roles, and per-user layer ownership tracking.

use std::collections::BTreeMap;
use std::fmt;

use layer_psd::LayerId;

use crate::CollabProtoError;

/// A 24-bit room code formatted as 6 uppercase hexadecimal digits (e.g. `A3F91C`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomCode(pub [u8; 3]);

impl RoomCode {
    /// Parses a 6-digit hexadecimal room code, trimming whitespace and an optional leading `#`.
    pub fn parse(raw: &str) -> Result<Self, CollabProtoError> {
        let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
        let bytes = s.as_bytes();
        if bytes.len() != 6 || !bytes.iter().all(|b| b.is_ascii_hexdigit()) {
            return Err(CollabProtoError::InvalidRoomCode);
        }
        let b0 = u8::from_str_radix(&s[0..2], 16).map_err(|_| CollabProtoError::InvalidRoomCode)?;
        let b1 = u8::from_str_radix(&s[2..4], 16).map_err(|_| CollabProtoError::InvalidRoomCode)?;
        let b2 = u8::from_str_radix(&s[4..6], 16).map_err(|_| CollabProtoError::InvalidRoomCode)?;
        Ok(Self([b0, b1, b2]))
    }

    /// Formats the room code as 6 uppercase hexadecimal characters.
    #[must_use]
    pub fn to_hex_string(self) -> String {
        format!("{:02X}{:02X}{:02X}", self.0[0], self.0[1], self.0[2])
    }
}

impl fmt::Display for RoomCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02X}{:02X}{:02X}", self.0[0], self.0[1], self.0[2])
    }
}

/// Unique collaborator identifier within a room (`1` is always the room host).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId(pub u32);

/// Role of a participant inside a collab room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollabRole {
    Host,
    Guest,
}

/// Document mode synchronized inside a collab room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollabMode {
    Canvas2D,
    Paint3D,
}

/// Public participant metadata broadcast to all peers in a room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub id: PeerId,
    pub name: String,
    pub role: CollabRole,
    pub color_rgb: [u8; 3],
}

/// Deterministic palette color assigned per peer ID for cursors and layer badges.
#[must_use]
pub fn peer_color_rgb(peer_id: PeerId) -> [u8; 3] {
    const PALETTE: [[u8; 3]; 8] = [
        [124, 92, 255],  // Violet (Host)
        [56, 189, 248],  // Sky
        [52, 211, 153],  // Emerald
        [251, 146, 60],  // Amber
        [244, 114, 182], // Pink
        [163, 230, 53],  // Lime
        [248, 113, 113], // Coral
        [96, 165, 250],  // Blue
    ];
    PALETTE[(peer_id.0.saturating_sub(1) as usize) % PALETTE.len()]
}

/// Allocates a collision-free `LayerId` partitioned by `peer_id` in the upper 32 bits.
#[must_use]
pub const fn alloc_peer_layer_id(peer_id: PeerId, local_seq: u32) -> LayerId {
    let seq = if local_seq == 0 { 1 } else { local_seq };
    LayerId(((peer_id.0 as u64) << 32) | (seq as u64))
}

/// Authoritative per-layer ownership table (`layer_id -> owner PeerId`).
///
/// Hosts may edit any layer regardless of owner. Guests may only edit layers
/// explicitly owned by their own `PeerId`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayerOwnershipMap {
    owners: BTreeMap<u64, PeerId>,
}

impl LayerOwnershipMap {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn assign(&mut self, layer_id: u64, owner: PeerId) {
        self.owners.insert(layer_id, owner);
    }

    pub fn remove(&mut self, layer_id: u64) {
        self.owners.remove(&layer_id);
    }

    #[must_use]
    pub fn owner_of(&self, layer_id: u64) -> Option<PeerId> {
        self.owners.get(&layer_id).copied()
    }

    #[must_use]
    pub fn entries(&self) -> &BTreeMap<u64, PeerId> {
        &self.owners
    }

    #[must_use]
    pub fn can_edit(&self, peer: PeerId, role: CollabRole, layer_id: u64) -> bool {
        match role {
            CollabRole::Host => true,
            CollabRole::Guest => self.owners.get(&layer_id).copied() == Some(peer),
        }
    }

    #[must_use]
    pub fn layers_owned_by(&self, peer: PeerId) -> Vec<u64> {
        self.owners
            .iter()
            .filter_map(|(&lid, &owner)| if owner == peer { Some(lid) } else { None })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_code_parses_and_formats_six_hex() {
        let code = RoomCode::parse(" #a3f91c ").unwrap();
        assert_eq!(code.0, [0xA3, 0xF9, 0x1C]);
        assert_eq!(code.to_hex_string(), "A3F91C");
        assert!(RoomCode::parse("12345").is_err());
        assert!(RoomCode::parse("1234567").is_err());
        assert!(RoomCode::parse("ZZZZZZ").is_err());
    }

    #[test]
    fn layer_ownership_enforces_host_vs_guest_permissions() {
        let mut map = LayerOwnershipMap::new();
        let host = PeerId(1);
        let guest_a = PeerId(2);
        let guest_b = PeerId(3);
        map.assign(10, host);
        map.assign(20, guest_a);

        assert!(map.can_edit(host, CollabRole::Host, 10));
        assert!(map.can_edit(host, CollabRole::Host, 20));
        assert!(map.can_edit(host, CollabRole::Host, 999));

        assert!(!map.can_edit(guest_a, CollabRole::Guest, 10));
        assert!(map.can_edit(guest_a, CollabRole::Guest, 20));
        assert!(!map.can_edit(guest_b, CollabRole::Guest, 20));
        assert!(!map.can_edit(guest_a, CollabRole::Guest, 999));

        map.assign(20, guest_b);
        assert!(!map.can_edit(guest_a, CollabRole::Guest, 20));
        assert!(map.can_edit(guest_b, CollabRole::Guest, 20));
    }

    #[test]
    fn partitioned_layer_ids_never_collide() {
        let a = alloc_peer_layer_id(PeerId(1), 1);
        let b = alloc_peer_layer_id(PeerId(2), 1);
        let c = alloc_peer_layer_id(PeerId(2), 2);
        assert_ne!(a, b);
        assert_ne!(b, c);
    }
}
