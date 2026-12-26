//! What the E220 module adds around a payload in normal mode, with fixed
//! addressing and the RSSI byte turned on.

/// UART speed the dongles are configured for (8N1).
pub const BAUD: u32 = 115_200;

/// Bytes for the module's UART that send `payload` to one address: three
/// header bytes, which are not transmitted, then the payload.
pub fn fixed(address: u16, channel: u8, payload: &[u8]) -> Vec<u8> {
    let [high, low] = address.to_be_bytes();
    let mut out = vec![high, low, channel];
    out.extend_from_slice(payload);
    out
}

/// The RSSI byte in dBm.
pub fn dbm(byte: u8) -> i16 {
    byte as i16 - 256
}

/// `dbm` as the byte the module would report, clamped to what fits.
pub fn rssi_byte(dbm: i16) -> u8 {
    (dbm.clamp(-256, -1) + 256) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_addressing_header() {
        assert_eq!(fixed(1, 0, b"hi"), [0, 1, 0, b'h', b'i']);
        assert_eq!(fixed(0x1234, 5, &[]), [0x12, 0x34, 5]);
    }

    #[test]
    fn rssi_conversion() {
        assert_eq!(dbm(0xC7), -57);
        assert_eq!(dbm(0xFF), -1);
        for b in 0..=255 {
            assert_eq!(rssi_byte(dbm(b)), b);
        }
        assert_eq!(rssi_byte(10), 0xFF);
    }
}
