//! MSVCRT-style qsort ordering used by CKBehavior::SortSubs. Equal priorities
//! are permuted. Algorithm follows agrofubris/ballance-3d's MIT-licensed
//! original-crt-qsort.ts at 426fbbc4259b1f27dfc75cfab1ab1950229f3e31;
//! source and unverified retail parity boundary are recorded in docs.

use std::cmp::Ordering;

pub fn sort_objects<T>(items: &mut [T], compare: impl Fn(&T, &T) -> Ordering) {
    if items.len() < 2 {
        return;
    }
    let comp = |items: &[T], a: isize, b: isize| compare(&items[a as usize], &items[b as usize]);
    let mut stack = Vec::new();
    let mut lo = 0_isize;
    let mut hi = items.len() as isize - 1;
    loop {
        let size = hi - lo + 1;
        let mut recurse = false;
        if size <= 8 {
            let mut end = hi;
            while end > lo {
                let mut max = lo;
                for p in lo + 1..=end {
                    if comp(items, p, max).is_gt() {
                        max = p;
                    }
                }
                items.swap(max as usize, end as usize);
                end -= 1;
            }
        } else {
            let mut mid = lo + size / 2;
            if comp(items, lo, mid).is_gt() {
                items.swap(lo as usize, mid as usize);
            }
            if comp(items, lo, hi).is_gt() {
                items.swap(lo as usize, hi as usize);
            }
            if comp(items, mid, hi).is_gt() {
                items.swap(mid as usize, hi as usize);
            }
            let mut low = lo;
            let mut high = hi;
            loop {
                if mid > low {
                    loop {
                        low += 1;
                        if low >= mid || comp(items, low, mid).is_gt() {
                            break;
                        }
                    }
                }
                if mid <= low {
                    loop {
                        low += 1;
                        if low > hi || comp(items, low, mid).is_gt() {
                            break;
                        }
                    }
                }
                loop {
                    high -= 1;
                    if high <= mid || comp(items, high, mid).is_le() {
                        break;
                    }
                }
                if high < low {
                    break;
                }
                items.swap(low as usize, high as usize);
                if mid == high {
                    mid = low;
                }
            }
            high += 1;
            if mid < high {
                loop {
                    high -= 1;
                    if high <= mid || comp(items, high, mid) != Ordering::Equal {
                        break;
                    }
                }
            }
            if mid >= high {
                loop {
                    high -= 1;
                    if high <= lo || comp(items, high, mid) != Ordering::Equal {
                        break;
                    }
                }
            }
            if high - lo >= hi - low {
                if lo < high {
                    stack.push((lo, high));
                }
                if low < hi {
                    lo = low;
                    recurse = true;
                }
            } else {
                if low < hi {
                    stack.push((low, hi));
                }
                if lo < high {
                    hi = high;
                    recurse = true;
                }
            }
        }
        if recurse {
            continue;
        }
        let Some((next_lo, next_hi)) = stack.pop() else {
            return;
        };
        lo = next_lo;
        hi = next_hi;
    }
}
