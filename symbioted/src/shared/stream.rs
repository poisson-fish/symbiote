//! The client, gateway and worker independently bound a line-oriented session.
//! No terminal bytes enter a model request, transcript, receipt or audit row.
use super::*;
use std::sync::{Arc, Mutex};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Terminal {
    pub call: Uuid,
    pub actor: String,
    pub client: String,
    pub segment: String,
    pub worker: String,
    pub policy: String,
    pub expires: u64,
}
#[derive(Default)]
pub(super) struct Buffer {
    data: String,
    total: usize,
}
impl Buffer {
    pub fn push(&mut self, text: &str, limit: usize) -> Result<()> {
        ensure!(self.total + text.len() <= limit, "stream limit");
        self.total += text.len();
        self.data.push_str(text);
        Ok(())
    }
    fn take(&mut self) -> String {
        let end = self.data.floor_char_boundary(8192);
        self.data.drain(..end).collect()
    }
}
#[derive(Clone, Default)]
pub(super) struct Stream {
    input: Arc<Mutex<Buffer>>,
    output: Arc<Mutex<Buffer>>,
}
impl Stream {
    pub fn input(&self, s: &str) -> Result<()> {
        self.input.lock().unwrap().push(s, 16384)
    }
    #[cfg(any(feature = "gateway", target_os = "linux"))]
    pub fn output(&self, s: &str) -> Result<()> {
        self.output.lock().unwrap().push(s, 65536)
    }
    #[cfg(any(feature = "gateway", target_os = "linux"))]
    pub fn read_input(&self) -> String {
        self.input.lock().unwrap().take()
    }
    pub fn read_output(&self) -> String {
        self.output.lock().unwrap().take()
    }
}

#[cfg(all(test, feature = "gateway"))]
mod tests {
    use super::*;
    #[test]
    fn draining_does_not_reset_limits() -> Result<()> {
        let io = Stream::default();
        let bytes = "a".repeat(8191) + "é";
        io.input(&bytes)?;
        assert_eq!(io.read_input().len(), 8191);
        assert_eq!(io.read_input(), "é");
        assert!(io.input(&bytes).is_err());
        io.output(&"x".repeat(65536))?;
        assert_eq!(io.read_output().len(), 8192);
        assert!(io.output("x").is_err());
        Ok(())
    }
}
