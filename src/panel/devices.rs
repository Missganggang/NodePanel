//! Device limits: how many addresses one customer may use at the same time, across all nodes.
//!
//! Whoever is connected keeps their slot; a device that arrives when all slots are taken is
//! refused until one becomes free. The refusal is an Xray rule for that customer and address, so
//! the customer's other devices, and other customers behind the same address, are not affected.

use super::desired::user_key;
use crate::shared::BlockedIp;
use std::collections::HashMap;

/// A slot is free this many seconds after the device's last connection. Long enough to bridge gaps
/// between reports, short enough that a phone moving from Wi-Fi to mobile data is not locked out.
const HOLD: i64 = 30;
/// How long a refused device is remembered after its last attempt.
const REFUSED_MEMORY: i64 = 600;

#[derive(Debug, Clone)]
pub struct Device {
    pub ip: String,
    pub node_id: i64,
    pub since: i64,
    pub seen: i64,
}

#[derive(Debug, Default)]
struct Slots {
    active: Vec<Device>,
    refused: Vec<Device>,
}

#[derive(Debug, Default)]
pub struct Devices {
    users: HashMap<i64, Slots>,
}

impl Devices {
    pub fn seen(&mut self, user_id: i64, node_id: i64, ip: &str, now: i64) {
        let slots = self.users.entry(user_id).or_default();
        let known = slots.active.iter_mut().chain(&mut slots.refused).find(|d| d.ip == ip);
        match known {
            Some(device) => {
                device.seen = now;
                device.node_id = node_id;
            }
            None => slots.active.push(Device { ip: ip.into(), node_id, since: now, seen: now }),
        }
    }

    /// Re-assigns slots. Returns true if the set of refused devices changed.
    pub fn enforce(&mut self, limits: &HashMap<i64, i64>, now: i64) -> bool {
        let mut changed = false;
        self.users.retain(|user_id, slots| {
            let limit = match limits.get(user_id) {
                Some(&limit) if limit > 0 => limit as usize,
                _ => usize::MAX,
            };
            let before: Vec<String> = slots.refused.iter().map(|d| d.ip.clone()).collect();
            slots.active.retain(|d| now - d.seen < HOLD);
            slots.refused.retain(|d| now - d.seen < REFUSED_MEMORY);
            while slots.active.len() < limit && !slots.refused.is_empty() {
                // The one that has waited longest gets the slot, and has HOLD seconds to use it.
                let mut next = slots.refused.remove(0);
                next.seen = now;
                next.since = now;
                slots.active.push(next);
            }
            if slots.active.len() > limit {
                slots.active.sort_by_key(|d| d.since);
                slots.refused.extend(slots.active.drain(limit..));
            }
            changed |= slots.refused.iter().map(|d| &d.ip).ne(before.iter());
            !(slots.active.is_empty() && slots.refused.is_empty())
        });
        changed
    }

    pub fn active(&self, user_id: i64) -> &[Device] {
        self.users.get(&user_id).map_or(&[], |s| &s.active)
    }

    pub fn refused(&self, user_id: i64) -> &[Device] {
        self.users.get(&user_id).map_or(&[], |s| &s.refused)
    }

    /// Everyone to turn away. It applies on every node, wherever the device was first seen.
    pub fn refusals(&self) -> Vec<BlockedIp> {
        let mut list: Vec<BlockedIp> = self
            .users
            .iter()
            .flat_map(|(id, slots)| slots.refused.iter().map(move |d| (*id, d)))
            .map(|(id, device)| BlockedIp { key: user_key(id), ip: device.ip.clone() })
            .collect();
        list.sort();
        list
    }

    /// Every device seen since `since`, including refused ones.
    pub fn recent(&self, since: i64) -> Vec<(i64, String, i64)> {
        let all = |s: &Slots| s.active.iter().chain(&s.refused).cloned().collect::<Vec<_>>();
        self.users
            .iter()
            .flat_map(|(id, slots)| all(slots).into_iter().map(move |d| (*id, d)))
            .filter(|(_, d)| d.seen >= since)
            .map(|(id, d)| (id, d.ip, d.node_id))
            .collect()
    }

    pub fn online_users(&self) -> impl Iterator<Item = i64> {
        self.users.iter().filter(|(_, s)| !s.active.is_empty()).map(|(id, _)| *id)
    }

    pub fn forget(&mut self, user_id: i64) {
        self.users.remove(&user_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ips(list: &[Device]) -> Vec<&str> {
        list.iter().map(|d| d.ip.as_str()).collect()
    }

    #[test]
    fn the_first_devices_keep_their_slots_and_the_next_waits_its_turn() {
        let mut d = Devices::default();
        let limits = HashMap::from([(1, 2)]);
        d.seen(1, 1, "phone", 0);
        d.seen(1, 2, "laptop", 1);
        assert!(!d.enforce(&limits, 1));
        d.seen(1, 1, "tv", 2);
        assert!(d.enforce(&limits, 2));
        assert_eq!(ips(d.active(1)), ["phone", "laptop"]);
        assert_eq!(ips(d.refused(1)), ["tv"]);

        // The laptop is switched off; the TV gets its slot once it has been gone long enough.
        for now in [10, 20, 30] {
            d.seen(1, 1, "phone", now);
            d.enforce(&limits, now);
        }
        assert_eq!(ips(d.refused(1)), ["tv"]);
        d.seen(1, 1, "phone", 31);
        assert!(d.enforce(&limits, 31));
        assert_eq!(ips(d.active(1)), ["phone", "tv"]);
        assert!(d.refused(1).is_empty());
    }

    #[test]
    fn the_same_address_on_two_nodes_is_one_device() {
        let mut d = Devices::default();
        d.seen(1, 1, "phone", 0);
        d.seen(1, 2, "phone", 1);
        assert!(!d.enforce(&HashMap::from([(1, 1)]), 1));
        assert_eq!(d.active(1).len(), 1);
    }

    #[test]
    fn no_limit_means_nobody_is_refused_and_raising_it_helps_at_once() {
        let mut d = Devices::default();
        for (i, ip) in ["a", "b", "c"].iter().enumerate() {
            d.seen(1, 1, ip, i as i64);
        }
        d.enforce(&HashMap::from([(1, 1)]), 3);
        assert_eq!(d.refused(1).len(), 2);
        assert!(d.enforce(&HashMap::new(), 4));
        assert!(d.refused(1).is_empty());
        assert_eq!(d.active(1).len(), 3);
    }

    #[test]
    fn a_refused_device_that_stops_trying_is_forgotten() {
        let mut d = Devices::default();
        let limits = HashMap::from([(1, 1)]);
        d.seen(1, 1, "phone", 0);
        d.seen(1, 1, "tv", 1);
        d.enforce(&limits, 1);
        for now in (10..=620).step_by(10) {
            d.seen(1, 1, "phone", now);
            d.enforce(&limits, now);
        }
        assert!(d.refused(1).is_empty());
    }
}
