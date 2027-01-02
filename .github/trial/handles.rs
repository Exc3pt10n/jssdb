// Do threads that read one file through one handle wait for each other on Windows?
use std::{fs::File, time::Instant, os::windows::fs::FileExt, io::Write};
fn main() {
    let path = std::env::temp_dir().join("handles.bin");
    let size = 512usize << 20;
    { let mut f = File::create(&path).unwrap(); let b: Vec<u8> = (0..1 << 20).map(|i| (i * 7 % 251) as u8).collect(); for _ in 0..512 { f.write_all(&b).unwrap(); } f.sync_all().unwrap(); }
    for block in [6usize << 10, 64 << 10, 1 << 20] {
        for threads in [1usize, 2, 4, 16] {
            for own in [false, true] {
                let shared = File::open(&path).unwrap();
                let run = || {
                    let t = Instant::now();
                    std::thread::scope(|s| for w in 0..threads {
                        let (shared, path) = (&shared, &path);
                        s.spawn(move || {
                            let mine = File::open(path).unwrap();
                            let f = if own { &mine } else { shared };
                            let mut out = vec![1u8; block];
                            let mut at = w * block;
                            while at + block <= size { assert_eq!(f.seek_read(&mut out, at as u64).unwrap(), block); at += threads * block; }
                        });
                    });
                    t.elapsed().as_secs_f64() * 1e3
                };
                run();
                let best = (0..4).map(|_| run()).fold(f64::MAX, f64::min);
                println!("block {:>4} KB threads {threads:>2} {} {best:.0} ms", block >> 10, if own { "own   " } else { "shared" });
            }
        }
    }
}
