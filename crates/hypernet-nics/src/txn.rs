//! 网络配置事务：保证「要么全成，要么全撤」。
//!
//! 网络层的危险在于残留：创建了虚拟网卡但路由没配上、IP 配上了但网关写错，
//! 都会让用户断网。这里用逆序回滚把所有"可撤销动作"登记起来，失败时一次性撤销。
//!
//! 用法：
//! ```ignore
//! let mut txn = NetworkTransaction::new();
//! let adapter = WintunAdapter::create(&api, "HyperNet", "HyperNet")?;
//! txn.on_rollback("close adapter", move || drop(adapter));
//! add_route(...)?;
//! txn.on_rollback("remove route", move || delete_route(...));
//! verify()?;          // 任一 ? 提前返回 → Drop 触发回滚
//! txn.commit();       // 全部成功，撤销动作丢弃
//! ```

/// 回滚动作 + 说明（说明用于日志与诊断，便于定位卡在哪一步）。
type Undo = Box<dyn FnOnce()>;

pub struct NetworkTransaction {
    steps: Vec<(&'static str, Undo)>,
    finished: bool,
}

impl Default for NetworkTransaction {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkTransaction {
    pub fn new() -> Self {
        Self {
            steps: Vec::new(),
            finished: false,
        }
    }

    /// 登记一个回滚动作。必须在对应资源创建成功后立即调用。
    pub fn on_rollback(&mut self, label: &'static str, undo: impl FnOnce() + 'static) {
        self.steps.push((label, Box::new(undo)));
    }

    pub fn step_count(&self) -> usize {
        self.steps.len()
    }

    /// 提交：放弃所有回滚动作。
    pub fn commit(&mut self) {
        self.finished = true;
        self.steps.clear();
    }

    /// 主动回滚：按登记的逆序执行。
    ///
    /// 单个动作 panic 或失败不影响其余动作——否则一个清理失败会导致后面的资源泄漏。
    /// 返回实际执行的步数。
    pub fn rollback(&mut self) -> usize {
        if self.finished {
            return 0;
        }
        self.finished = true;

        let mut done = 0;
        while let Some((label, undo)) = self.steps.pop() {
            // 回滚动作不应 panic；真发生了也要继续撤销其余步骤
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(undo));
            if result.is_err() {
                eprintln!("[txn] 回滚步骤 panic: {label}");
            }
            done += 1;
        }
        done
    }
}

impl Drop for NetworkTransaction {
    fn drop(&mut self) {
        if !self.finished {
            let n = self.rollback();
            if n > 0 {
                eprintln!("[txn] 未提交的事务被自动回滚，撤销 {n} 步");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn rollback_runs_in_reverse_order() {
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        {
            let mut txn = NetworkTransaction::new();
            let o1 = Arc::clone(&order);
            txn.on_rollback("first", move || o1.lock().unwrap().push(1));
            let o2 = Arc::clone(&order);
            txn.on_rollback("second", move || o2.lock().unwrap().push(2));
            // 不 commit，期望 Drop 时回滚
        }

        assert_eq!(*order.lock().unwrap(), vec![2, 1], "应逆序撤销");
    }

    #[test]
    fn commit_discards_undo() {
        let count = Arc::new(AtomicUsize::new(0));
        {
            let mut txn = NetworkTransaction::new();
            let c = Arc::clone(&count);
            txn.on_rollback("x", move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            txn.commit();
        }
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn panicking_undo_does_not_stop_others() {
        let count = Arc::new(AtomicUsize::new(0));
        {
            let mut txn = NetworkTransaction::new();
            let c1 = Arc::clone(&count);
            txn.on_rollback("ok1", move || {
                c1.fetch_add(1, Ordering::SeqCst);
            });
            txn.on_rollback("boom", move || panic!("清理失败"));
            let c2 = Arc::clone(&count);
            txn.on_rollback("ok2", move || {
                c2.fetch_add(1, Ordering::SeqCst);
            });
        }
        assert_eq!(count.load(Ordering::SeqCst), 2, "panic 不应阻断其余撤销");
    }
}
