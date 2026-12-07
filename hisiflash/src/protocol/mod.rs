//! Protocol implementations.

pub mod crc;
pub mod seboot;
pub mod ymodem;

// Re-export common types
pub use seboot::{
    CommandType, FlashFormat, ImageType, NvFlag, SebootAck, SebootFrame, contains_handshake_ack,
};
