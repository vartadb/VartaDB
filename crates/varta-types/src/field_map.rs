//! Compact sorted field map optimized for small document objects (`OD-P3-W69-001`).
//!
//! Stores up to [`COMPACT_SPILL_THRESHOLD`] entries in an exact-sized, ascending-key-sorted
//! `Box<[(FieldKey, V)]>` with inline storage for UTF-8 keys up to [`INLINE_KEY_MAX_BYTES`]
//! bytes, spilling to a heap-boxed `BTreeMap<String, V>` above the threshold (and compacting
//! back at or below [`COMPACT_SHRINK_THRESHOLD`]).
//!
//! Invariants:
//! - `#![forbid(unsafe_code)]` (zero unsafe code).
//! - Deterministic ascending UTF-8 byte key order matching `BTreeMap<String, V>`.
//! - Duplicate-key overwrite semantics (`insert`, `FromIterator`, `Deserialize`) match
//!   `BTreeMap<String, V>` (last value wins).
//! - `Serialize`/`Deserialize` wire format is identical to `BTreeMap<String, V>`.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::iter::FusedIterator;
use std::marker::PhantomData;
use std::ops::{Deref, Index};

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::value::Value;

/// Maximum UTF-8 byte length stored inline inside [`FieldKey`] without a heap allocation.
pub const INLINE_KEY_MAX_BYTES: usize = 22;

/// Maximum number of fields kept in the compact sorted slice before spilling to `BTreeMap`.
pub const COMPACT_SPILL_THRESHOLD: usize = 16;

/// Shrink threshold below which a spilled `BTreeMap` compacts back into a sorted slice
/// (hysteresis prevents thrashing around [`COMPACT_SPILL_THRESHOLD`]).
pub const COMPACT_SHRINK_THRESHOLD: usize = 8;

/// Immutable UTF-8 field name that stores short keys (`<= 22` bytes) inline with zero heap
/// allocation and longer keys in an exact-sized `Box<str>`.
#[derive(Clone)]
pub struct FieldKey(FieldKeyRepr);

#[derive(Clone)]
enum FieldKeyRepr {
    Inline {
        len: u8,
        bytes: [u8; INLINE_KEY_MAX_BYTES],
    },
    Heap(Box<str>),
}

impl FieldKey {
    /// Constructs a [`FieldKey`] from a string slice, using inline storage when
    /// `key.len() <= INLINE_KEY_MAX_BYTES`.
    pub fn new(key: &str) -> Self {
        if key.len() <= INLINE_KEY_MAX_BYTES {
            let mut bytes = [0u8; INLINE_KEY_MAX_BYTES];
            bytes[..key.len()].copy_from_slice(key.as_bytes());
            Self(FieldKeyRepr::Inline {
                len: key.len() as u8,
                bytes,
            })
        } else {
            Self(FieldKeyRepr::Heap(Box::from(key)))
        }
    }

    /// Constructs a [`FieldKey`] from an owned `String`, avoiding a separate heap allocation
    /// when `key.len() <= INLINE_KEY_MAX_BYTES`.
    pub fn from_string(key: String) -> Self {
        if key.len() <= INLINE_KEY_MAX_BYTES {
            Self::new(&key)
        } else {
            Self(FieldKeyRepr::Heap(key.into_boxed_str()))
        }
    }

    /// Returns the key as a UTF-8 string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            FieldKeyRepr::Inline { len, bytes } => {
                let end = usize::from(*len).min(INLINE_KEY_MAX_BYTES);
                std::str::from_utf8(&bytes[..end]).unwrap_or("")
            }
            FieldKeyRepr::Heap(s) => s.as_ref(),
        }
    }

    /// Converts this key into an owned `String`.
    pub fn into_string(self) -> String {
        match self.0 {
            FieldKeyRepr::Inline { len, bytes } => {
                let end = usize::from(len).min(INLINE_KEY_MAX_BYTES);
                std::str::from_utf8(&bytes[..end]).unwrap_or("").to_string()
            }
            FieldKeyRepr::Heap(s) => String::from(s),
        }
    }

    /// Returns `true` if the key is stored inline (no heap allocation).
    pub fn is_inline(&self) -> bool {
        matches!(self.0, FieldKeyRepr::Inline { .. })
    }
}

impl Deref for FieldKey {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for FieldKey {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for FieldKey {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for FieldKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for FieldKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for FieldKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for FieldKey {}

impl PartialEq<str> for FieldKey {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for FieldKey {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for FieldKey {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialOrd for FieldKey {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FieldKey {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for FieldKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl From<&str> for FieldKey {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for FieldKey {
    fn from(value: String) -> Self {
        Self::from_string(value)
    }
}

impl From<FieldKey> for String {
    fn from(value: FieldKey) -> Self {
        value.into_string()
    }
}

/// Compact sorted map with ascending key order and `BTreeMap<String, V>` behavioral parity.
///
/// `size_of::<FieldMap<V>>()` is 16 bytes on 64-bit targets (smaller than `BTreeMap<String, V>`
/// at 24 bytes due to `NonNull` niche packing across the boxed slice and boxed overflow map).
/// Small maps (`<= COMPACT_SPILL_THRESHOLD` entries) live in a single exact-sized heap slice
/// with inline short keys, avoiding `BTreeMap`'s 11-slot `LeafNode` overhead.
pub struct FieldMap<V = Value>(FieldMapRepr<V>);

enum FieldMapRepr<V> {
    Compact(Box<[(FieldKey, V)]>),
    // Boxing `BTreeMap` keeps `FieldMap` at 16 bytes (`Document` shrinks 48 -> 40 bytes)
    // and only allocates the extra indirection for rare >16-field documents.
    #[allow(clippy::box_collection)]
    Large(Box<BTreeMap<String, V>>),
}

impl<V> FieldMap<V> {
    /// Creates an empty [`FieldMap`] without allocating on the heap.
    #[inline]
    pub fn new() -> Self {
        Self(FieldMapRepr::Compact(Box::from([])))
    }

    /// Returns the number of entries in the map.
    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            FieldMapRepr::Compact(slice) => slice.len(),
            FieldMapRepr::Large(map) => map.len(),
        }
    }

    /// Returns `true` if the map contains no entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if the map is currently using the compact sorted-slice representation.
    #[inline]
    pub fn is_compact(&self) -> bool {
        matches!(self.0, FieldMapRepr::Compact(_))
    }

    /// Returns `true` if the map has spilled to the `BTreeMap` representation.
    #[inline]
    pub fn is_large(&self) -> bool {
        matches!(self.0, FieldMapRepr::Large(_))
    }

    /// Looks up a value by key.
    #[inline]
    pub fn get(&self, key: &str) -> Option<&V> {
        match &self.0 {
            FieldMapRepr::Compact(slice) => slice
                .binary_search_by(|(k, _)| k.as_str().cmp(key))
                .ok()
                .map(|idx| &slice[idx].1),
            FieldMapRepr::Large(map) => map.get(key),
        }
    }

    /// Looks up a mutable reference to a value by key.
    #[inline]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        match &mut self.0 {
            FieldMapRepr::Compact(slice) => slice
                .binary_search_by(|(k, _)| k.as_str().cmp(key))
                .ok()
                .map(|idx| &mut slice[idx].1),
            FieldMapRepr::Large(map) => map.get_mut(key),
        }
    }

    /// Returns the key-value pair corresponding to the supplied key.
    #[inline]
    pub fn get_key_value(&self, key: &str) -> Option<(&str, &V)> {
        match &self.0 {
            FieldMapRepr::Compact(slice) => slice
                .binary_search_by(|(k, _)| k.as_str().cmp(key))
                .ok()
                .map(|idx| (slice[idx].0.as_str(), &slice[idx].1)),
            FieldMapRepr::Large(map) => map.get_key_value(key).map(|(k, v)| (k.as_str(), v)),
        }
    }

    /// Returns `true` if the map contains a value for the specified key.
    #[inline]
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Inserts a key-value pair into the map, returning the previous value if the key already
    /// existed (last-wins overwrite parity with `BTreeMap::insert`).
    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        match &mut self.0 {
            FieldMapRepr::Compact(slice) => {
                match slice.binary_search_by(|(k, _)| k.as_str().cmp(key.as_str())) {
                    Ok(idx) => Some(std::mem::replace(&mut slice[idx].1, value)),
                    Err(idx) => {
                        if slice.len() >= COMPACT_SPILL_THRESHOLD {
                            let old = std::mem::replace(slice, Box::from([]));
                            let mut map = BTreeMap::new();
                            for (k, v) in old.into_vec() {
                                map.insert(k.into_string(), v);
                            }
                            map.insert(key, value);
                            self.0 = FieldMapRepr::Large(Box::new(map));
                            None
                        } else {
                            let old = std::mem::replace(slice, Box::from([]));
                            let mut old_vec = old.into_vec();
                            let mut new_vec = Vec::with_capacity(old_vec.len() + 1);
                            new_vec.extend(old_vec.drain(..idx));
                            new_vec.push((FieldKey::from_string(key), value));
                            new_vec.extend(old_vec);
                            *slice = new_vec.into_boxed_slice();
                            None
                        }
                    }
                }
            }
            FieldMapRepr::Large(map) => map.insert(key, value),
        }
    }

    /// Removes a key from the map, returning its value if present.
    pub fn remove(&mut self, key: &str) -> Option<V> {
        let (removed, should_compact) = match &mut self.0 {
            FieldMapRepr::Compact(slice) => {
                let idx = slice.binary_search_by(|(k, _)| k.as_str().cmp(key)).ok()?;
                let old = std::mem::replace(slice, Box::from([]));
                let mut old_vec = old.into_vec();
                if old_vec.len() == 1 {
                    return old_vec.pop().map(|(_, v)| v);
                }
                let mut new_vec = Vec::with_capacity(old_vec.len() - 1);
                new_vec.extend(old_vec.drain(..idx));
                let val = old_vec.drain(..1).next().map(|(_, v)| v);
                new_vec.extend(old_vec);
                *slice = new_vec.into_boxed_slice();
                (val, false)
            }
            FieldMapRepr::Large(map) => {
                let val = map.remove(key);
                (val, map.len() <= COMPACT_SHRINK_THRESHOLD)
            }
        };

        if should_compact {
            let owned = std::mem::replace(&mut self.0, FieldMapRepr::Compact(Box::from([])));
            if let FieldMapRepr::Large(boxed_map) = owned {
                *self = Self::from_btree_map(*boxed_map);
            }
        }
        removed
    }

    /// Clears the map, releasing heap allocations.
    pub fn clear(&mut self) {
        self.0 = FieldMapRepr::Compact(Box::from([]));
    }

    /// Converts a sorted, deduplicated [`BTreeMap<String, V>`] into a [`FieldMap<V>`] in a
    /// single exact-sized allocation when `map.len() <= COMPACT_SPILL_THRESHOLD`.
    pub fn from_btree_map(map: BTreeMap<String, V>) -> Self {
        if map.is_empty() {
            Self::new()
        } else if map.len() <= COMPACT_SPILL_THRESHOLD {
            let mut vec = Vec::with_capacity(map.len());
            for (k, v) in map {
                vec.push((FieldKey::from_string(k), v));
            }
            Self(FieldMapRepr::Compact(vec.into_boxed_slice()))
        } else {
            Self(FieldMapRepr::Large(Box::new(map)))
        }
    }

    /// Converts this map into an owned [`BTreeMap<String, V>`] by cloning entries.
    pub fn to_btree_map(&self) -> BTreeMap<String, V>
    where
        V: Clone,
    {
        match &self.0 {
            FieldMapRepr::Compact(slice) => slice
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.clone()))
                .collect(),
            FieldMapRepr::Large(map) => (**map).clone(),
        }
    }

    /// Consumes this map and returns an owned [`BTreeMap<String, V>`].
    pub fn into_btree_map(self) -> BTreeMap<String, V> {
        match self.0 {
            FieldMapRepr::Compact(slice) => slice
                .into_vec()
                .into_iter()
                .map(|(k, v)| (k.into_string(), v))
                .collect(),
            FieldMapRepr::Large(map) => *map,
        }
    }

    /// Returns the first (lexicographically smallest) key-value pair.
    pub fn first_key_value(&self) -> Option<(&str, &V)> {
        match &self.0 {
            FieldMapRepr::Compact(slice) => slice.first().map(|(k, v)| (k.as_str(), v)),
            FieldMapRepr::Large(map) => map.first_key_value().map(|(k, v)| (k.as_str(), v)),
        }
    }

    /// Returns the last (lexicographically largest) key-value pair.
    pub fn last_key_value(&self) -> Option<(&str, &V)> {
        match &self.0 {
            FieldMapRepr::Compact(slice) => slice.last().map(|(k, v)| (k.as_str(), v)),
            FieldMapRepr::Large(map) => map.last_key_value().map(|(k, v)| (k.as_str(), v)),
        }
    }

    /// Iterates over entries in deterministic ascending key order.
    #[inline]
    pub fn iter(&self) -> Iter<'_, V> {
        match &self.0 {
            FieldMapRepr::Compact(slice) => Iter(IterInner::Compact(slice.iter())),
            FieldMapRepr::Large(map) => Iter(IterInner::Large(map.iter())),
        }
    }

    /// Iterates over mutable value references in deterministic ascending key order.
    #[inline]
    pub fn iter_mut(&mut self) -> IterMut<'_, V> {
        match &mut self.0 {
            FieldMapRepr::Compact(slice) => IterMut(IterMutInner::Compact(slice.iter_mut())),
            FieldMapRepr::Large(map) => IterMut(IterMutInner::Large(map.iter_mut())),
        }
    }

    /// Iterates over keys in deterministic ascending order.
    #[inline]
    pub fn keys(&self) -> Keys<'_, V> {
        Keys(self.iter())
    }

    /// Iterates over values in deterministic ascending key order.
    #[inline]
    pub fn values(&self) -> Values<'_, V> {
        Values(self.iter())
    }

    /// Iterates over mutable values in deterministic ascending key order.
    #[inline]
    pub fn values_mut(&mut self) -> ValuesMut<'_, V> {
        ValuesMut(self.iter_mut())
    }

    /// Builds a [`FieldMap<V>`] from a `Vec<(String, V)>`, preserving last-wins semantics for
    /// duplicate keys and producing a single exact-sized compact allocation when small.
    fn from_dedup_sorted_vec(entries: Vec<(FieldKey, V)>) -> Self {
        if entries.is_empty() {
            Self::new()
        } else {
            Self(FieldMapRepr::Compact(entries.into_boxed_slice()))
        }
    }
}

impl<V> Default for FieldMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Clone> Clone for FieldMap<V> {
    fn clone(&self) -> Self {
        match &self.0 {
            FieldMapRepr::Compact(slice) => {
                if slice.is_empty() {
                    Self::new()
                } else {
                    let mut vec = Vec::with_capacity(slice.len());
                    vec.extend_from_slice(slice);
                    Self(FieldMapRepr::Compact(vec.into_boxed_slice()))
                }
            }
            FieldMapRepr::Large(map) => Self(FieldMapRepr::Large(map.clone())),
        }
    }
}

impl<V: fmt::Debug> fmt::Debug for FieldMap<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<V: PartialEq> PartialEq for FieldMap<V> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<V: Eq> Eq for FieldMap<V> {}

impl<V: PartialEq> PartialEq<BTreeMap<String, V>> for FieldMap<V> {
    fn eq(&self, other: &BTreeMap<String, V>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter().map(|(k, v)| (k.as_str(), v)))
    }
}

impl<V: PartialEq> PartialEq<FieldMap<V>> for BTreeMap<String, V> {
    fn eq(&self, other: &FieldMap<V>) -> bool {
        other == self
    }
}

impl<V: PartialOrd> PartialOrd for FieldMap<V> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}

impl<V: Ord> Ord for FieldMap<V> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}

impl<V: Hash> Hash for FieldMap<V> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for (k, v) in self.iter() {
            k.hash(state);
            v.hash(state);
        }
    }
}

impl<V> From<BTreeMap<String, V>> for FieldMap<V> {
    fn from(value: BTreeMap<String, V>) -> Self {
        Self::from_btree_map(value)
    }
}

impl<V> From<FieldMap<V>> for BTreeMap<String, V> {
    fn from(value: FieldMap<V>) -> Self {
        value.into_btree_map()
    }
}

impl<V, const N: usize> From<[(String, V); N]> for FieldMap<V> {
    fn from(arr: [(String, V); N]) -> Self {
        arr.into_iter().collect()
    }
}

impl<V> FromIterator<(String, V)> for FieldMap<V> {
    fn from_iter<T: IntoIterator<Item = (String, V)>>(iter: T) -> Self {
        let mut small: Vec<(FieldKey, V)> = Vec::new();
        let mut large: Option<BTreeMap<String, V>> = None;

        for (k, v) in iter {
            if let Some(map) = large.as_mut() {
                map.insert(k, v);
                continue;
            }
            match small.binary_search_by(|(ek, _)| ek.as_str().cmp(k.as_str())) {
                Ok(idx) => {
                    small[idx].1 = v;
                }
                Err(idx) => {
                    if small.len() >= COMPACT_SPILL_THRESHOLD {
                        let mut map = BTreeMap::new();
                        for (ek, ev) in small.drain(..) {
                            map.insert(ek.into_string(), ev);
                        }
                        map.insert(k, v);
                        large = Some(map);
                    } else {
                        small.insert(idx, (FieldKey::from_string(k), v));
                    }
                }
            }
        }

        match large {
            Some(map) => Self(FieldMapRepr::Large(Box::new(map))),
            None => Self::from_dedup_sorted_vec(small),
        }
    }
}

impl<V> Extend<(String, V)> for FieldMap<V> {
    fn extend<T: IntoIterator<Item = (String, V)>>(&mut self, iter: T) {
        if self.is_empty() {
            *self = iter.into_iter().collect();
            return;
        }
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

#[allow(clippy::expect_used)]
impl<V> Index<&str> for FieldMap<V> {
    type Output = V;

    #[inline]
    fn index(&self, key: &str) -> &Self::Output {
        self.get(key).expect("no entry found for key")
    }
}

/// Borrowing iterator over `(&str, &V)` in ascending key order.
pub struct Iter<'a, V>(IterInner<'a, V>);

impl<V> fmt::Debug for Iter<'_, V>
where
    V: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            IterInner::Compact(it) => f.debug_list().entries(it.clone()).finish(),
            IterInner::Large(it) => f.debug_list().entries(it.clone()).finish(),
        }
    }
}

enum IterInner<'a, V> {
    Compact(std::slice::Iter<'a, (FieldKey, V)>),
    Large(std::collections::btree_map::Iter<'a, String, V>),
}

impl<'a, V> Iterator for Iter<'a, V> {
    type Item = (&'a str, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IterInner::Compact(it) => it.next().map(|(k, v)| (k.as_str(), v)),
            IterInner::Large(it) => it.next().map(|(k, v)| (k.as_str(), v)),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            IterInner::Compact(it) => it.size_hint(),
            IterInner::Large(it) => it.size_hint(),
        }
    }
}

impl<V> DoubleEndedIterator for Iter<'_, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IterInner::Compact(it) => it.next_back().map(|(k, v)| (k.as_str(), v)),
            IterInner::Large(it) => it.next_back().map(|(k, v)| (k.as_str(), v)),
        }
    }
}

impl<V> ExactSizeIterator for Iter<'_, V> {}
impl<V> FusedIterator for Iter<'_, V> {}

/// Borrowing iterator over `(&str, &mut V)` in ascending key order.
pub struct IterMut<'a, V>(IterMutInner<'a, V>);

impl<V> fmt::Debug for IterMut<'_, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IterMut").field("len", &self.len()).finish()
    }
}

enum IterMutInner<'a, V> {
    Compact(std::slice::IterMut<'a, (FieldKey, V)>),
    Large(std::collections::btree_map::IterMut<'a, String, V>),
}

impl<'a, V> Iterator for IterMut<'a, V> {
    type Item = (&'a str, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IterMutInner::Compact(it) => it.next().map(|(k, v)| (k.as_str(), v)),
            IterMutInner::Large(it) => it.next().map(|(k, v)| (k.as_str(), v)),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            IterMutInner::Compact(it) => it.size_hint(),
            IterMutInner::Large(it) => it.size_hint(),
        }
    }
}

impl<V> DoubleEndedIterator for IterMut<'_, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IterMutInner::Compact(it) => it.next_back().map(|(k, v)| (k.as_str(), v)),
            IterMutInner::Large(it) => it.next_back().map(|(k, v)| (k.as_str(), v)),
        }
    }
}

impl<V> ExactSizeIterator for IterMut<'_, V> {}
impl<V> FusedIterator for IterMut<'_, V> {}

/// Owning iterator over `(String, V)` in ascending key order.
pub struct IntoIter<V>(IntoIterInner<V>);

impl<V> fmt::Debug for IntoIter<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntoIter")
            .field("len", &self.len())
            .finish()
    }
}

enum IntoIterInner<V> {
    Compact(std::vec::IntoIter<(FieldKey, V)>),
    Large(std::collections::btree_map::IntoIter<String, V>),
}

impl<V> Iterator for IntoIter<V> {
    type Item = (String, V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IntoIterInner::Compact(it) => it.next().map(|(k, v)| (k.into_string(), v)),
            IntoIterInner::Large(it) => it.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            IntoIterInner::Compact(it) => it.size_hint(),
            IntoIterInner::Large(it) => it.size_hint(),
        }
    }
}

impl<V> DoubleEndedIterator for IntoIter<V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            IntoIterInner::Compact(it) => it.next_back().map(|(k, v)| (k.into_string(), v)),
            IntoIterInner::Large(it) => it.next_back(),
        }
    }
}

impl<V> ExactSizeIterator for IntoIter<V> {}
impl<V> FusedIterator for IntoIter<V> {}

/// Iterator over field keys (`&str`) in ascending order.
pub struct Keys<'a, V>(Iter<'a, V>);

impl<V: fmt::Debug> fmt::Debug for Keys<'_, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.clone().map(|(k, _)| k))
            .finish()
    }
}

impl<'a, V> Iterator for Keys<'a, V> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(k, _)| k)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<V> DoubleEndedIterator for Keys<'_, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(k, _)| k)
    }
}

impl<V> ExactSizeIterator for Keys<'_, V> {}
impl<V> FusedIterator for Keys<'_, V> {}

/// Iterator over field values (`&V`) in ascending key order.
pub struct Values<'a, V>(Iter<'a, V>);

impl<V: fmt::Debug> fmt::Debug for Values<'_, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.clone().map(|(_, v)| v))
            .finish()
    }
}

impl<'a, V> Iterator for Values<'a, V> {
    type Item = &'a V;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, v)| v)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<V> DoubleEndedIterator for Values<'_, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(_, v)| v)
    }
}

impl<V> ExactSizeIterator for Values<'_, V> {}
impl<V> FusedIterator for Values<'_, V> {}

/// Iterator over mutable field values (`&mut V`) in ascending key order.
pub struct ValuesMut<'a, V>(IterMut<'a, V>);

impl<V> fmt::Debug for ValuesMut<'_, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValuesMut")
            .field("len", &self.len())
            .finish()
    }
}

impl<'a, V> Iterator for ValuesMut<'a, V> {
    type Item = &'a mut V;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, v)| v)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<V> DoubleEndedIterator for ValuesMut<'_, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(_, v)| v)
    }
}

impl<V> ExactSizeIterator for ValuesMut<'_, V> {}
impl<V> FusedIterator for ValuesMut<'_, V> {}

impl<'a, V> Clone for Iter<'a, V> {
    fn clone(&self) -> Self {
        match &self.0 {
            IterInner::Compact(it) => Self(IterInner::Compact(it.clone())),
            IterInner::Large(it) => Self(IterInner::Large(it.clone())),
        }
    }
}

impl<V> IntoIterator for FieldMap<V> {
    type Item = (String, V);
    type IntoIter = IntoIter<V>;

    fn into_iter(self) -> Self::IntoIter {
        match self.0 {
            FieldMapRepr::Compact(slice) => {
                IntoIter(IntoIterInner::Compact(slice.into_vec().into_iter()))
            }
            FieldMapRepr::Large(map) => IntoIter(IntoIterInner::Large(map.into_iter())),
        }
    }
}

impl<'a, V> IntoIterator for &'a FieldMap<V> {
    type Item = (&'a str, &'a V);
    type IntoIter = Iter<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, V> IntoIterator for &'a mut FieldMap<V> {
    type Item = (&'a str, &'a mut V);
    type IntoIter = IterMut<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<V: Serialize> Serialize for FieldMap<V> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_map(self.iter())
    }
}

struct FieldMapVisitor<V>(PhantomData<V>);

impl<'de, V> Visitor<'de> for FieldMapVisitor<V>
where
    V: Deserialize<'de>,
{
    type Value = FieldMap<V>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut small: Vec<(FieldKey, V)> = Vec::new();
        let mut large: Option<BTreeMap<String, V>> = None;

        while let Some((key, value)) = access.next_entry::<String, V>()? {
            if let Some(map) = large.as_mut() {
                map.insert(key, value);
                continue;
            }
            match small.binary_search_by(|(ek, _)| ek.as_str().cmp(key.as_str())) {
                Ok(idx) => {
                    small[idx].1 = value;
                }
                Err(idx) => {
                    if small.len() >= COMPACT_SPILL_THRESHOLD {
                        let mut map = BTreeMap::new();
                        for (ek, ev) in small.drain(..) {
                            map.insert(ek.into_string(), ev);
                        }
                        map.insert(key, value);
                        large = Some(map);
                    } else {
                        small.insert(idx, (FieldKey::from_string(key), value));
                    }
                }
            }
        }

        match large {
            Some(map) => Ok(FieldMap(FieldMapRepr::Large(Box::new(map)))),
            None => Ok(FieldMap::from_dedup_sorted_vec(small)),
        }
    }
}

impl<'de, V> Deserialize<'de> for FieldMap<V>
where
    V: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(FieldMapVisitor(PhantomData))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::hash_map::DefaultHasher;

    use proptest::prelude::*;

    use super::*;

    fn hash_of<T: Hash>(value: &T) -> u64 {
        let mut h = DefaultHasher::new();
        value.hash(&mut h);
        h.finish()
    }

    #[test]
    fn field_key_inline_and_heap_parity() {
        let short = FieldKey::new("bucket");
        assert!(short.is_inline());
        assert_eq!(short.as_str(), "bucket");

        let exact = "a".repeat(INLINE_KEY_MAX_BYTES);
        let k_exact = FieldKey::from_string(exact.clone());
        assert!(k_exact.is_inline());
        assert_eq!(k_exact.as_str(), exact.as_str());

        let long = "a".repeat(INLINE_KEY_MAX_BYTES + 1);
        let k_long = FieldKey::from_string(long.clone());
        assert!(!k_long.is_inline());
        assert_eq!(k_long.as_str(), long.as_str());
        assert!(k_exact < k_long);
        assert_ne!(k_exact, k_long);
        assert_eq!(hash_of(&k_exact), hash_of(&exact));
        assert_eq!(hash_of(&k_long), hash_of(&long));
        assert_eq!(k_long.into_string(), long);

        // Multi-byte UTF-8 boundary check
        let utf8_22 = "é".repeat(11);
        assert_eq!(utf8_22.len(), 22);
        let k_utf8 = FieldKey::new(&utf8_22);
        assert!(k_utf8.is_inline());
        assert_eq!(k_utf8.as_str(), utf8_22);
    }

    #[test]
    fn layout_sizes_are_compact() {
        println!(
            "SIZE_OF FieldKey={} Value={} FieldMap={} Pair={} BTreeMap={}",
            std::mem::size_of::<FieldKey>(),
            std::mem::size_of::<Value>(),
            std::mem::size_of::<FieldMap>(),
            std::mem::size_of::<(FieldKey, Value)>(),
            std::mem::size_of::<BTreeMap<String, Value>>(),
        );
        assert_eq!(std::mem::size_of::<FieldKey>(), 24);
        assert_eq!(std::mem::size_of::<FieldMap>(), 16);
    }

    #[test]
    fn insert_spill_shrink_and_overwrite_parity() {
        let mut fm = FieldMap::new();
        let mut bm = BTreeMap::new();
        assert!(fm.is_empty());
        assert!(fm.is_compact());

        for i in (0..=COMPACT_SPILL_THRESHOLD).rev() {
            let k = format!("k{i:02}");
            assert_eq!(fm.insert(k.clone(), i as i64), bm.insert(k, i as i64));
        }
        assert!(fm.is_large());
        assert_eq!(fm, bm);
        assert_eq!(hash_of(&fm), hash_of(&bm));

        // Overwrite existing key returns previous value.
        assert_eq!(
            fm.insert("k05".to_string(), 999),
            bm.insert("k05".to_string(), 999)
        );
        assert_eq!(fm, bm);

        // Remove down to shrink threshold -> compacts back.
        for i in COMPACT_SHRINK_THRESHOLD..=COMPACT_SPILL_THRESHOLD {
            let k = format!("k{i:02}");
            assert_eq!(fm.remove(&k), bm.remove(&k));
        }
        assert!(fm.is_compact());
        assert_eq!(fm, bm);
        assert_eq!(fm.remove("nonexistent"), None);
        assert_eq!(hash_of(&fm), hash_of(&bm));

        // Reverse iteration and ExactSizeIterator parity.
        let rev_fm: Vec<(&str, i64)> = fm.iter().rev().map(|(k, v)| (k, *v)).collect();
        let rev_bm: Vec<(&str, i64)> = bm.iter().rev().map(|(k, v)| (k.as_str(), *v)).collect();
        assert_eq!(rev_fm, rev_bm);

        let keys_fm: Vec<&str> = fm.keys().collect();
        let keys_bm: Vec<&str> = bm.keys().map(String::as_str).collect();
        assert_eq!(keys_fm, keys_bm);

        let vals_fm: Vec<i64> = fm.values().copied().collect();
        let vals_bm: Vec<i64> = bm.values().copied().collect();
        assert_eq!(vals_fm, vals_bm);

        for (k, v) in fm.iter_mut() {
            assert!(k.starts_with('k'));
            *v += 1;
        }
        for v in bm.values_mut() {
            *v += 1;
        }
        assert_eq!(fm, bm);
        assert_eq!(fm["k00"], bm["k00"]);
        assert_eq!(fm.first_key_value().map(|(k, v)| (k, *v)), Some(("k00", 1)));
        assert_eq!(fm.last_key_value().map(|(k, v)| (k, *v)), Some(("k07", 8)));

        let owned_fm: Vec<(String, i64)> = fm.into_iter().collect();
        let owned_bm: Vec<(String, i64)> = bm.into_iter().collect();
        assert_eq!(owned_fm, owned_bm);
    }

    #[test]
    fn serde_json_wire_and_duplicate_key_last_wins_parity() {
        let dup_json = r#"{"z": 1, "a": 2, "z": 3, "m": 4, "a": 5}"#;
        let fm: FieldMap<i64> = serde_json::from_str(dup_json).unwrap();
        let bm: BTreeMap<String, i64> = serde_json::from_str(dup_json).unwrap();
        assert_eq!(fm, bm);
        assert!(fm.is_compact());
        assert_eq!(
            serde_json::to_string(&fm).unwrap(),
            serde_json::to_string(&bm).unwrap()
        );

        // Above spill threshold with duplicates.
        let mut pairs = Vec::new();
        for i in (0..24).rev() {
            pairs.push(format!("\"f{i:02}\": {i}"));
        }
        pairs.push("\"f00\": 1000".to_string());
        pairs.push("\"f23\": 2000".to_string());
        let big_json = format!("{{{}}}", pairs.join(","));
        let fm_big: FieldMap<i64> = serde_json::from_str(&big_json).unwrap();
        let bm_big: BTreeMap<String, i64> = serde_json::from_str(&big_json).unwrap();
        assert!(fm_big.is_large());
        assert_eq!(fm_big, bm_big);
        assert_eq!(
            serde_json::to_string(&fm_big).unwrap(),
            serde_json::to_string(&bm_big).unwrap()
        );

        // Negative: invalid JSON type rejected.
        assert!(serde_json::from_str::<FieldMap<i64>>("[1, 2, 3]").is_err());
    }

    #[test]
    fn from_iter_duplicate_keys_last_wins_and_bounded_small_map() {
        let pairs: Vec<(String, i64)> = (0..1000)
            .map(|i| ("dup".to_string(), i))
            .chain(std::iter::once(("alpha".to_string(), -1)))
            .collect();
        let fm: FieldMap<i64> = pairs.iter().cloned().collect();
        let bm: BTreeMap<String, i64> = pairs.into_iter().collect();
        assert!(fm.is_compact());
        assert_eq!(fm, bm);
        assert_eq!(fm.get("dup"), Some(&999));
    }

    #[test]
    fn cross_repr_equality_ordering_and_hash() {
        let small_from_bt: FieldMap<i64> =
            BTreeMap::from([("a".to_string(), 1), ("b".to_string(), 2)]).into();
        let mut spilled_then_shrunk = FieldMap::new();
        for i in 0..20 {
            spilled_then_shrunk.insert(format!("k{i:02}"), i);
        }
        for i in 0..20 {
            spilled_then_shrunk.remove(&format!("k{i:02}"));
        }
        spilled_then_shrunk.insert("b".to_string(), 2);
        spilled_then_shrunk.insert("a".to_string(), 1);

        assert_eq!(small_from_bt, spilled_then_shrunk);
        assert_eq!(small_from_bt.cmp(&spilled_then_shrunk), Ordering::Equal);
        assert_eq!(hash_of(&small_from_bt), hash_of(&spilled_then_shrunk));
    }

    proptest! {
        #[test]
        fn prop_field_map_matches_btreemap(
            ops in proptest::collection::vec(
                (any::<u8>(), "[a-z0-9_]{0,30}", any::<i64>()),
                0..64
            )
        ) {
            let mut fm = FieldMap::<i64>::new();
            let mut bm = BTreeMap::<String, i64>::new();

            for (op, key, val) in ops {
                match op % 3 {
                    0 => {
                        prop_assert_eq!(fm.insert(key.clone(), val), bm.insert(key, val));
                    }
                    1 => {
                        prop_assert_eq!(fm.remove(&key), bm.remove(&key));
                    }
                    _ => {
                        prop_assert_eq!(fm.get(&key), bm.get(&key));
                    }
                }
                prop_assert_eq!(fm.len(), bm.len());
                prop_assert_eq!(fm.is_empty(), bm.is_empty());
                prop_assert_eq!(&fm, &bm);
                prop_assert_eq!(hash_of(&fm), hash_of(&bm));
            }

            let fm2 = FieldMap::from_btree_map(bm.clone());
            prop_assert_eq!(&fm, &fm2);
            prop_assert_eq!(fm.cmp(&fm2), Ordering::Equal);
            prop_assert_eq!(
                serde_json::to_string(&fm).unwrap(),
                serde_json::to_string(&bm).unwrap()
            );
        }
    }
}
