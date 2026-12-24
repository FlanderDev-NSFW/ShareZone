//! Signed list items (DESIGN.md §14). A device may get another device's list from a third one,
//! so the transport doesn't prove who wrote an item; its signature does.

use sharezone_proto::{ListItem, ZoneId};

use crate::{DeviceKey, Result, keys};

/// Fill in the source device and the signature.
pub fn sign(key: &DeviceKey, zone: &ZoneId, mut item: ListItem) -> ListItem {
    item.source_device = key.id();
    item.signature = key.sign(&item.signing_bytes(zone));
    item
}

/// Checks the signature only, not whether the device may share in the zone.
pub fn verify(zone: &ZoneId, item: &ListItem) -> Result<()> {
    keys::verify(&item.source_device, &item.signing_bytes(zone), &item.signature)
}

#[cfg(test)]
mod tests {
    use sharezone_proto::ListBody;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn nothing_in_an_item_can_be_changed() {
        let (key, zone) = (DeviceKey::generate(), Uuid::now_v7());
        let body = ListBody { epoch: 1, meta_ct: vec![1, 2], thumb_ct: Some(vec![3]) };
        let item = ListItem { source_device: String::new(), seq: 5, entry_id: Uuid::now_v7(), created_at: 10, expires_at: 20, body: Some(body), signature: vec![] };
        let good = sign(&key, &zone, item);
        verify(&zone, &good).unwrap();
        assert!(verify(&Uuid::now_v7(), &good).is_err(), "moved to another zone");
        let change = |f: &dyn Fn(&mut ListItem)| {
            let mut i = good.clone();
            f(&mut i);
            verify(&zone, &i).is_err()
        };
        assert!(change(&|i| i.source_device = DeviceKey::generate().id()));
        assert!(change(&|i| i.seq += 1));
        assert!(change(&|i| i.entry_id = Uuid::now_v7()));
        assert!(change(&|i| i.created_at += 1));
        assert!(change(&|i| i.expires_at += 1));
        assert!(change(&|i| i.body = None), "turned into a removal");
        assert!(change(&|i| i.body.as_mut().unwrap().epoch = 2));
        assert!(change(&|i| i.body.as_mut().unwrap().thumb_ct = None));
        // Bytes can't move from one part to the next.
        assert!(change(&|i| {
            let b = i.body.as_mut().unwrap();
            b.meta_ct = vec![1];
            b.thumb_ct = Some(vec![2, 3]);
        }));
    }
}
