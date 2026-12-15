use sunset::{Runner, Server, Event, ServEvent, SignKey, KeyType};

static mut INBUF: [[u8; 8192]; 4] = [[0; 8192]; 4];
static mut OUTBUF: [[u8; 8192]; 4] = [[0; 8192]; 4];

pub struct SshSession {
    pub runner: Runner<'static, Server>,
}

pub fn init_session(id: usize) -> Result<SshSession, sunset::Error> {
    let runner = unsafe { Runner::new_server(&mut INBUF[id], &mut OUTBUF[id]) };
    let key = SignKey::generate(KeyType::Ed25519, None)?;
    Ok(SshSession { runner })
}
