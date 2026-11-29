//! # pexus-mesh
//!
//! 移动端消息承载：P2P 直连优先、Nostr relay 备用。签名身份与 Nostr 生态互通。

pub mod identity;
pub mod message;
pub mod node;
pub mod nostr;
pub mod p2p;

pub use identity::Identity;
pub use message::{Channel, MeshMessage};
pub use node::{DeliveryReport, MeshConfig, MeshConversation, MeshNode};
pub use nostr::{NostrEvent, NostrRelay};
pub use p2p::P2pNode;
