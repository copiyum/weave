use anyhow::{Context, Result, anyhow};
use weave_core::{EntityRef, RelationshipTuple, Revision, TenantId};

pub const TENANT: u32 = 1;
pub const LIVE: u64 = u64::MAX;
pub const SPINE_BASE: u64 = 9_000_000_000_000_000_000;

pub const USER: u8 = 1;
pub const DOCUMENT: u8 = 2;
pub const GROUP: u8 = 3;
pub const FOLDER: u8 = 4;

pub const VIEWER: u8 = 1;
pub const MEMBER: u8 = 2;
pub const BLOCKED: u8 = 3;
pub const PARENT: u8 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record {
    pub resource_kind: u8,
    pub resource_id: u64,
    pub relation: u8,
    pub subject_kind: u8,
    pub subject_id: u64,
    pub subject_relation: u8,
}

pub fn spine_records() -> Vec<Record> {
    let mut rows = vec![
        Record::direct(DOCUMENT, SPINE_BASE + 1, VIEWER, USER, 1),
        Record::userset(
            DOCUMENT,
            SPINE_BASE + 2,
            VIEWER,
            GROUP,
            SPINE_BASE + 20,
            MEMBER,
        ),
        Record::direct(GROUP, SPINE_BASE + 20, MEMBER, USER, 2),
        Record::direct(DOCUMENT, SPINE_BASE + 3, VIEWER, USER, 3),
        Record::direct(DOCUMENT, SPINE_BASE + 3, BLOCKED, USER, 3),
        Record::direct(DOCUMENT, SPINE_BASE + 4, PARENT, FOLDER, SPINE_BASE + 4),
        Record::direct(FOLDER, SPINE_BASE + 4, VIEWER, USER, 4),
    ];
    for (offset, depth) in [8_u64, 32, 64, 128].into_iter().enumerate() {
        let document = SPINE_BASE + 100 + u64::try_from(offset).unwrap_or_default();
        let first_group = SPINE_BASE + 1_000 + u64::try_from(offset).unwrap_or_default() * 1_000;
        rows.push(Record::userset(
            DOCUMENT,
            document,
            VIEWER,
            GROUP,
            first_group,
            MEMBER,
        ));
        for step in 0..depth {
            let group = first_group + step;
            if step + 1 == depth {
                rows.push(Record::direct(GROUP, group, MEMBER, USER, depth));
            } else {
                rows.push(Record::userset(
                    GROUP,
                    group,
                    MEMBER,
                    GROUP,
                    group + 1,
                    MEMBER,
                ));
            }
        }
    }
    rows
}

pub fn record_at(index: u64) -> Record {
    let document = index / 4;
    let user_count = 100_000_u64;
    let direct_user = document % user_count;
    match index % 4 {
        0 => Record::direct(DOCUMENT, document, VIEWER, USER, direct_user),
        1 => Record::userset(DOCUMENT, document, VIEWER, GROUP, document, MEMBER),
        2 => Record::direct(GROUP, document, MEMBER, USER, (document + 1) % user_count),
        _ if document.is_multiple_of(10) => {
            Record::direct(DOCUMENT, document, BLOCKED, USER, direct_user)
        }
        _ => Record::direct(
            DOCUMENT,
            document,
            BLOCKED,
            USER,
            (document + 2) % user_count,
        ),
    }
}

impl Record {
    pub const fn direct(
        resource_kind: u8,
        resource_id: u64,
        relation: u8,
        subject_kind: u8,
        subject_id: u64,
    ) -> Self {
        Self {
            resource_kind,
            resource_id,
            relation,
            subject_kind,
            subject_id,
            subject_relation: 0,
        }
    }

    pub const fn userset(
        resource_kind: u8,
        resource_id: u64,
        relation: u8,
        subject_kind: u8,
        subject_id: u64,
        subject_relation: u8,
    ) -> Self {
        Self {
            resource_kind,
            resource_id,
            relation,
            subject_kind,
            subject_id,
            subject_relation,
        }
    }
}

pub fn forward_key(record: Record, created: u64) -> [u8; 32] {
    let mut key = [0; 32];
    key[0..4].copy_from_slice(&TENANT.to_be_bytes());
    key[4] = record.resource_kind;
    key[5..13].copy_from_slice(&record.resource_id.to_be_bytes());
    key[13] = record.relation;
    key[14] = record.subject_kind;
    key[15..23].copy_from_slice(&record.subject_id.to_be_bytes());
    key[23] = record.subject_relation;
    key[24..32].copy_from_slice(&created.to_be_bytes());
    key
}

pub fn reverse_key(record: Record, created: u64) -> [u8; 32] {
    let mut key = [0; 32];
    key[0..4].copy_from_slice(&TENANT.to_be_bytes());
    key[4] = record.subject_kind;
    key[5..13].copy_from_slice(&record.subject_id.to_be_bytes());
    key[13] = record.subject_relation;
    key[14] = record.resource_kind;
    key[15] = record.relation;
    key[16..24].copy_from_slice(&record.resource_id.to_be_bytes());
    key[24..32].copy_from_slice(&created.to_be_bytes());
    key
}

pub fn resource_key(record: Record, created: u64) -> [u8; 21] {
    let mut key = [0; 21];
    key[0..4].copy_from_slice(&TENANT.to_be_bytes());
    key[4] = record.resource_kind;
    key[5..13].copy_from_slice(&record.resource_id.to_be_bytes());
    key[13..21].copy_from_slice(&created.to_be_bytes());
    key
}

pub fn forward_prefix(resource_kind: u8, resource_id: u64, relation: u8) -> [u8; 14] {
    let mut key = [0; 14];
    key[0..4].copy_from_slice(&TENANT.to_be_bytes());
    key[4] = resource_kind;
    key[5..13].copy_from_slice(&resource_id.to_be_bytes());
    key[13] = relation;
    key
}

pub fn reverse_prefix(subject_kind: u8, subject_id: u64, subject_relation: u8) -> [u8; 14] {
    let mut key = [0; 14];
    key[0..4].copy_from_slice(&TENANT.to_be_bytes());
    key[4] = subject_kind;
    key[5..13].copy_from_slice(&subject_id.to_be_bytes());
    key[13] = subject_relation;
    key
}

pub fn resource_prefix(resource_kind: u8) -> [u8; 5] {
    let mut key = [0; 5];
    key[0..4].copy_from_slice(&TENANT.to_be_bytes());
    key[4] = resource_kind;
    key
}

pub fn upper_bound(prefix: &[u8]) -> Vec<u8> {
    let mut upper = prefix.to_vec();
    for byte in upper.iter_mut().rev() {
        if *byte != u8::MAX {
            *byte += 1;
            return upper;
        }
        *byte = 0;
    }
    vec![u8::MAX]
}

pub fn decode_forward(key: &[u8], deleted: u64, revision: Revision) -> Result<Option<Record>> {
    if key.len() != 32 {
        return Err(anyhow!("invalid forward key length {}", key.len()));
    }
    let created = read_u64(&key[24..32])?;
    if created > revision.as_u64() || deleted <= revision.as_u64() {
        return Ok(None);
    }
    Ok(Some(Record {
        resource_kind: key[4],
        resource_id: read_u64(&key[5..13])?,
        relation: key[13],
        subject_kind: key[14],
        subject_id: read_u64(&key[15..23])?,
        subject_relation: key[23],
    }))
}

pub fn decode_reverse(key: &[u8], deleted: u64, revision: Revision) -> Result<Option<Record>> {
    if key.len() != 32 {
        return Err(anyhow!("invalid reverse key length {}", key.len()));
    }
    let created = read_u64(&key[24..32])?;
    if created > revision.as_u64() || deleted <= revision.as_u64() {
        return Ok(None);
    }
    Ok(Some(Record {
        resource_kind: key[14],
        resource_id: read_u64(&key[16..24])?,
        relation: key[15],
        subject_kind: key[4],
        subject_id: read_u64(&key[5..13])?,
        subject_relation: key[13],
    }))
}

pub fn decode_resource(key: &[u8], deleted: u64, revision: Revision) -> Result<Option<(u8, u64)>> {
    if key.len() != 21 {
        return Err(anyhow!("invalid resource key length {}", key.len()));
    }
    let created = read_u64(&key[13..21])?;
    if created > revision.as_u64() || deleted <= revision.as_u64() {
        return Ok(None);
    }
    Ok(Some((key[4], read_u64(&key[5..13])?)))
}

pub fn record_to_tuple(record: Record) -> Result<RelationshipTuple> {
    let tenant = TenantId::new("t1")?;
    let resource = EntityRef::new(
        kind_name(record.resource_kind)?,
        record.resource_id.to_string(),
    )?;
    let subject = if record.subject_relation == 0 {
        EntityRef::new(
            kind_name(record.subject_kind)?,
            record.subject_id.to_string(),
        )?
    } else {
        EntityRef::subject_set(
            kind_name(record.subject_kind)?,
            record.subject_id.to_string(),
            relation_name(record.subject_relation)?,
        )?
    };
    Ok(RelationshipTuple::new(
        tenant,
        resource,
        relation_name(record.relation)?,
        subject,
    )?)
}

pub fn kind_tag(name: &str) -> Result<u8> {
    match name {
        "user" => Ok(USER),
        "document" => Ok(DOCUMENT),
        "group" => Ok(GROUP),
        "folder" => Ok(FOLDER),
        _ => Err(anyhow!("unknown kind {name}")),
    }
}

pub fn relation_tag(name: &str) -> Result<u8> {
    match name {
        "viewer" => Ok(VIEWER),
        "member" => Ok(MEMBER),
        "blocked" => Ok(BLOCKED),
        "parent" => Ok(PARENT),
        _ => Err(anyhow!("unknown relation {name}")),
    }
}

pub fn kind_name(tag: u8) -> Result<&'static str> {
    match tag {
        USER => Ok("user"),
        DOCUMENT => Ok("document"),
        GROUP => Ok("group"),
        FOLDER => Ok("folder"),
        _ => Err(anyhow!("unknown kind tag {tag}")),
    }
}

pub fn relation_name(tag: u8) -> Result<&'static str> {
    match tag {
        VIEWER => Ok("viewer"),
        MEMBER => Ok("member"),
        BLOCKED => Ok("blocked"),
        PARENT => Ok("parent"),
        _ => Err(anyhow!("unknown relation tag {tag}")),
    }
}

pub fn read_u64(bytes: &[u8]) -> Result<u64> {
    let array: [u8; 8] = bytes.try_into().context("expected eight bytes")?;
    Ok(u64::from_be_bytes(array))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_sort_by_prefix() -> Result<()> {
        let record = Record::userset(DOCUMENT, 42, VIEWER, GROUP, 7, MEMBER);
        let key = forward_key(record, 3);
        assert!(key.starts_with(&forward_prefix(DOCUMENT, 42, VIEWER)));
        assert_eq!(
            decode_forward(&key, LIVE, Revision::from_u64(3))?,
            Some(record)
        );
        assert_eq!(decode_forward(&key, 3, Revision::from_u64(3))?, None);
        let reverse = reverse_key(record, 3);
        assert!(reverse.starts_with(&reverse_prefix(GROUP, 7, MEMBER)));
        assert_eq!(
            decode_reverse(&reverse, LIVE, Revision::from_u64(3))?,
            Some(record)
        );
        Ok(())
    }

    #[test]
    fn generated_exclusion_is_real() {
        let direct = record_at(40);
        let blocked = record_at(43);
        assert_eq!(direct.resource_id, blocked.resource_id);
        assert_eq!(direct.subject_id, blocked.subject_id);
    }
}
