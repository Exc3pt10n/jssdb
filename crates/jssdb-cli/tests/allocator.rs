//! mimalloc 3.3.2 crashed on Windows when the first thing a thread did with memory was to resize
//! a block within its size, as threads that load a CSV file do. That is why JSSDB uses version 2.
#![cfg(windows)]

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[test]
fn a_thread_may_start_with_resizing() {
    for len in [100, 1000, 10_000, 100_000] {
        let mut text = String::with_capacity(len);
        text.extend(std::iter::repeat_n('x', len - len / 50));
        let text = std::thread::scope(|s| s.spawn(move || {
            text.shrink_to_fit();
            text
        }).join().unwrap());
        assert_eq!(text.len(), len - len / 50);
    }
}
