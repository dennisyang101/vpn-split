/// A failed command: message for stderr (may be empty) and exit status.
pub struct Failure(pub String, pub u8);

impl From<String> for Failure {
    fn from(msg: String) -> Self {
        Failure(msg, 1)
    }
}

impl From<&str> for Failure {
    fn from(msg: &str) -> Self {
        Failure(msg.into(), 1)
    }
}

pub type CmdResult = Result<(), Failure>;
