//! 有界只保留最新帧的队列。
//!
//! 队列满时丢弃最旧元素，保证编码/回调慢时不会积压陈旧帧；`dropped()` 记录被丢弃的数量。

use std::collections::VecDeque;

/// 有界最新帧队列（容量为 1 或 2 时即“只保留最新”）。
#[derive(Debug, Clone)]
pub struct LatestFrameQueue<T> {
    items: VecDeque<T>,
    capacity: usize,
    dropped: u64,
}

impl<T> LatestFrameQueue<T> {
    /// 创建容量至少为 1 的队列。
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            items: VecDeque::with_capacity(capacity),
            capacity,
            dropped: 0,
        }
    }

    /// 队列容量。
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 当前元素数量。
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 累计被丢弃的旧元素数量。
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// 压入新元素；超过容量时丢弃最旧元素。
    pub fn push(&mut self, item: T) {
        while self.items.len() >= self.capacity {
            self.items.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.items.push_back(item);
    }

    /// 取出并返回最新元素（丢弃其余更旧元素）。
    pub fn pop_latest(&mut self) -> Option<T> {
        let latest = self.items.pop_back();
        if latest.is_some() && !self.items.is_empty() {
            let extra = self.items.len() as u64;
            self.items.clear();
            self.dropped = self.dropped.saturating_add(extra);
        }
        latest
    }

    /// 取出最旧元素（FIFO 顺序）。
    pub fn pop_front(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    /// 查看最新元素引用。
    pub fn peek_latest(&self) -> Option<&T> {
        self.items.back()
    }

    /// 清空队列（不计入丢弃计数）。
    pub fn clear(&mut self) {
        self.items.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_latest_and_drops_oldest() {
        let mut q = LatestFrameQueue::new(2);
        assert_eq!(q.capacity(), 2);
        q.push(1);
        q.push(2);
        assert_eq!(q.len(), 2);
        assert_eq!(q.dropped(), 0);
        q.push(3);
        assert_eq!(q.len(), 2);
        assert_eq!(q.dropped(), 1);
        assert_eq!(q.peek_latest(), Some(&3));
        assert_eq!(q.pop_latest(), Some(3));
        assert!(q.is_empty());
        // 旧的 2 在 pop_latest 时一并丢弃
        assert_eq!(q.dropped(), 2);

        q.push(4);
        q.push(5);
        assert_eq!(q.pop_front(), Some(4));
        assert_eq!(q.pop_front(), Some(5));
    }

    #[test]
    fn capacity_one_always_latest() {
        let mut q = LatestFrameQueue::new(1);
        q.push("a");
        q.push("b");
        q.push("c");
        assert_eq!(q.len(), 1);
        assert_eq!(q.dropped(), 2);
        assert_eq!(q.pop_latest(), Some("c"));
        assert_eq!(q.pop_latest(), None);
    }

    #[test]
    fn zero_capacity_is_clamped_to_one() {
        let mut q: LatestFrameQueue<i32> = LatestFrameQueue::new(0);
        assert_eq!(q.capacity(), 1);
        q.push(7);
        assert_eq!(q.pop_latest(), Some(7));
    }

    #[test]
    fn clear_resets_items_not_dropped() {
        let mut q = LatestFrameQueue::new(2);
        q.push(1);
        q.push(2);
        q.push(3);
        assert_eq!(q.dropped(), 1);
        q.clear();
        assert!(q.is_empty());
        assert_eq!(q.dropped(), 1);
    }
}
