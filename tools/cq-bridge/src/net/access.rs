//! What the network part knows of the rules in force: the addresses and the
//! fingerprints (`docs/BRIDGE.md`, section 5.8). It has nothing of a session
//! or of the queue.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use cq::bridge::values::ComputerName;

use crate::rules::{Computer, Rules};
use crate::values::{Address, Fingerprint, Subnet};

/// One remote computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// To dial, in this order, and to accept connections from.
    pub addresses: Vec<Address>,
    /// Only to accept connections from.
    pub allow_from: Vec<Subnet>,
    pub port: u16,
    pub fingerprints: Vec<Fingerprint>,
}

impl Peer {
    fn of(computer: &Computer) -> Self {
        Self {
            addresses: computer.addresses.clone(),
            allow_from: computer.allow_from.clone(),
            port: computer.port,
            fingerprints: computer.fingerprints.clone(),
        }
    }

    /// It may connect from there.
    pub fn may_come_from(&self, source: SocketAddr) -> bool {
        self.allow_from.iter().any(|n| n.has(source.ip()))
            || self.addresses.iter().any(|a| a.is_of(source))
    }

    /// This computer may dial it there.
    pub fn may_be_at(&self, address: SocketAddr) -> bool {
        self.port == address.port() && self.addresses.iter().any(|a| a.is_of(address))
    }
}

/// The part of the rules in force that the network part needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// This computer's own addresses, to listen on and to dial from.
    pub own: Vec<Address>,
    /// To listen on.
    pub port: u16,
    pub computers: BTreeMap<ComputerName, Peer>,
}

impl Access {
    pub fn of(in_force: &Rules) -> Self {
        let computers = in_force.computers.iter();
        Self {
            own: in_force.listen.addresses.clone(),
            port: in_force.listen.port,
            computers: computers.map(|(n, c)| (n.clone(), Peer::of(c))).collect(),
        }
    }

    /// Some computer may connect from there.
    pub fn lists(&self, source: SocketAddr) -> bool {
        self.computers.values().any(|p| p.may_come_from(source))
    }

    /// The computer with this certificate.
    pub fn computer(&self, fingerprint: &Fingerprint) -> Option<(&ComputerName, &Peer)> {
        self.computers
            .iter()
            .find(|(_, p)| p.fingerprints.contains(fingerprint))
    }

    pub fn fingerprints(&self) -> Vec<Fingerprint> {
        let all = self.computers.values().flat_map(|p| &p.fingerprints);
        all.copied().collect()
    }
}
