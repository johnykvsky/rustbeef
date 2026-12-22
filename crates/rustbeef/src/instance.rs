//! One window at a time: a second start hands its files to the first and ends.

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(2);

pub enum Instance {
    /// We are the first.
    First(Listener),
    /// Another one has taken the files.
    Told,
}

pub struct Listener {
    socket: UnixListener,
    /// Held as long as the program runs.
    _lock: File,
}

/// `dir` must belong to the user alone.
pub fn claim(dir: &Path, paths: &[PathBuf]) -> io::Result<Instance> {
    std::fs::create_dir_all(dir)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("rustbeef.lock"))?;
    let address = dir.join("rustbeef.sock");
    // The other one may be starting or ending just now, so try for a while.
    for _ in 0..20 {
        match lock.try_lock() {
            Ok(()) => {
                // Left over: we hold the lock.
                let _ = std::fs::remove_file(&address);
                let socket = UnixListener::bind(&address)?;
                return Ok(Instance::First(Listener {
                    socket,
                    _lock: lock,
                }));
            }
            Err(TryLockError::WouldBlock) => {
                if tell(&address, paths).is_ok() {
                    return Ok(Instance::Told);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Err(io::Error::other(
        "another rustbeef is running but does not answer",
    ))
}

fn tell(address: &Path, paths: &[PathBuf]) -> io::Result<()> {
    let mut stream = UnixStream::connect(address)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    for path in paths {
        // The other one runs in another folder.
        stream.write_all(std::path::absolute(path)?.as_os_str().as_bytes())?;
        stream.write_all(&[0])?;
    }
    stream.shutdown(Shutdown::Write)?;
    stream.read_exact(&mut [0])
}

impl Listener {
    /// Calls `receive` with the files of every later start, until it returns false.
    pub fn listen(self, mut receive: impl FnMut(Vec<PathBuf>) -> bool + Send + 'static) {
        std::thread::spawn(move || {
            // All of it, or the lock would be given up right here.
            let listener = self;
            for stream in listener.socket.incoming() {
                let Ok(paths) = stream.and_then(|stream| answer(&stream)) else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                if !receive(paths) {
                    return;
                }
            }
        });
    }
}

fn answer(mut stream: &UnixStream) -> io::Result<Vec<PathBuf>> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let mut data = Vec::new();
    stream.read_to_end(&mut data)?;
    stream.write_all(&[1])?;
    let paths = data
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty());
    Ok(paths
        .map(|path| OsString::from_vec(path.to_vec()).into())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_start_tells_the_first() {
        let dir = std::env::temp_dir().join(format!("rustbeef-instance-{}", std::process::id()));
        let Ok(Instance::First(listener)) = claim(&dir, &[]) else {
            panic!()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        listener.listen(move |paths| tx.send(paths).is_ok());
        let odd = PathBuf::from(OsString::from_vec(b"/music/a\nb \xff.mp3".to_vec()));
        for paths in [vec![odd, "/x y.cue".into()], vec![]] {
            assert!(matches!(claim(&dir, &paths), Ok(Instance::Told)));
            assert_eq!(rx.recv_timeout(PATIENCE).unwrap(), paths);
        }
        assert!(matches!(claim(&dir, &["a.mp3".into()]), Ok(Instance::Told)));
        assert_eq!(rx.recv().unwrap(), [std::path::absolute("a.mp3").unwrap()]);

        // Once the first has ended, there is a new first.
        drop(rx);
        assert!(matches!(claim(&dir, &[]), Ok(Instance::Told)));
        assert!(matches!(claim(&dir, &[]), Ok(Instance::First(_))));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
