//! `org.h2.util.SmallLRUCache`: a `LinkedHashMap` in access order that drops its eldest entry once it holds more
//! than its size.

/// `SmallLRUCache<K, V>`. The entries are kept eldest first; a `get` or `put` moves its entry to the end.
#[derive(Debug)]
pub struct SmallLruCache<K, V> {
    size: usize,
    entries: Vec<(K, V)>,
}

impl<K: PartialEq, V> SmallLruCache<K, V> {
    /// `SmallLRUCache.newInstance(size)`.
    pub fn new(size: usize) -> Self {
        SmallLruCache { size, entries: Vec::new() }
    }

    /// `get(key)`: in access order, a hit becomes the youngest entry.
    pub fn get(&mut self, key: &K) -> Option<&mut V> {
        let i = self.entries.iter().position(|(k, _)| k == key)?;
        let e = self.entries.remove(i);
        self.entries.push(e);
        self.entries.last_mut().map(|(_, v)| v)
    }

    /// `put(key, value)`, then `removeEldestEntry`: `size() > size` drops the eldest.
    pub fn put(&mut self, key: K, value: V) {
        if let Some(i) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(i);
        }
        self.entries.push((key, value));
        if self.entries.len() > self.size {
            self.entries.remove(0);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::SmallLruCache;

    #[test]
    fn the_least_recently_used_entry_goes_first() {
        let mut c = SmallLruCache::new(2);
        c.put("a", 1);
        c.put("b", 2);
        assert_eq!(c.get(&"a"), Some(&mut 1));
        c.put("c", 3);
        assert_eq!(c.get(&"b"), None);
        assert_eq!(c.get(&"a"), Some(&mut 1));
        assert_eq!(c.get(&"c"), Some(&mut 3));
        c.put("c", 4);
        assert_eq!(c.len(), 2);
        assert_eq!(c.get(&"c"), Some(&mut 4));
    }
}
