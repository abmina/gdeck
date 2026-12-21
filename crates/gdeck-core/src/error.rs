use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// No matching reply arrived in time (device asleep, offline or not listening).
    Timeout,
    /// The device answered with a HID++ 2.0 error code.
    Device { feature_index: u8, function: u8, code: u8 },
    /// The receiver answered with a HID++ 1.0 error (usually: paired device is offline).
    Receiver { code: u8 },
    /// The device does not have the feature this operation needs.
    FeatureNotSupported(u16),
    /// A reply was shorter or shaped differently than the protocol requires.
    BadReply(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn device_error_name(code: u8) -> &'static str {
        match code {
            0 => "NoError",
            1 => "Unknown",
            2 => "InvalidArgument",
            3 => "OutOfRange",
            4 => "HardwareError",
            5 => "LogitechInternal",
            6 => "InvalidFeatureIndex",
            7 => "InvalidFunctionId",
            8 => "Busy",
            9 => "Unsupported",
            _ => "?",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                write!(f, "permission denied (is the udev rule installed? see Solaar's 42-logitech-unify-permissions.rules)")
            }
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Timeout => write!(f, "no reply (device asleep or offline?)"),
            Error::Device { feature_index, function, code } => write!(
                f,
                "device error {} (0x{code:02x}) for feature index {feature_index} function {function}",
                Self::device_error_name(*code)
            ),
            Error::Receiver { code } => write!(f, "receiver error 0x{code:02x} (device offline?)"),
            Error::FeatureNotSupported(id) => write!(f, "feature 0x{id:04X} not supported by this device"),
            Error::BadReply(what) => write!(f, "malformed reply: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
