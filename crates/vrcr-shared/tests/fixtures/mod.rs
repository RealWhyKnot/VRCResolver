use vrcr_shared::wrapper_identity;

const PE_OFFSET: usize = 0x80;
const DIRECTORIES: usize = PE_OFFSET + 24 + 112;

pub(crate) fn bundled(seed: usize) -> Vec<u8> {
    let len = usize::try_from(wrapper_identity::OURS_SIZE_CEILING).unwrap_or(0) + 4096;
    (0..len)
        .map(|index| {
            u8::try_from((index * 7 + seed) & 0xFF).expect("masked fixture value fits one byte")
        })
        .collect()
}

pub(crate) fn complete_bundled(seed: usize) -> Vec<u8> {
    let len = usize::try_from(wrapper_identity::OURS_SIZE_CEILING).unwrap_or(0) + 4096;
    let mut bytes: Vec<u8> = (0..len)
        .map(|index| {
            u8::try_from((index * 7 + 1) & 0xFF).expect("masked fixture value fits one byte")
        })
        .collect();
    bytes[PE_OFFSET..DIRECTORIES + 16 * 8].fill(0);
    bytes[0] = b'M';
    bytes[1] = b'Z';
    bytes[0x3C..0x40].copy_from_slice(&u32::try_from(PE_OFFSET).unwrap_or(0).to_le_bytes());
    bytes[PE_OFFSET..PE_OFFSET + 4].copy_from_slice(b"PE\0\0");
    bytes[PE_OFFSET + 24..PE_OFFSET + 26].copy_from_slice(&0x20Bu16.to_le_bytes());
    let cert = u32::try_from(1024 * seed).unwrap_or(0);
    let start = u32::try_from(len).unwrap_or(0) - cert;
    bytes[DIRECTORIES + 32..DIRECTORIES + 36].copy_from_slice(&start.to_le_bytes());
    bytes[DIRECTORIES + 36..DIRECTORIES + 40].copy_from_slice(&cert.to_le_bytes());
    bytes
}

pub(crate) fn cut(mut bytes: Vec<u8>, count: usize) -> Vec<u8> {
    bytes.truncate(bytes.len() - count);
    bytes
}

pub(crate) fn wrapper() -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..8192)
        .map(|index| u8::try_from((index * 31) & 0xFF).expect("masked fixture value fits one byte"))
        .collect();
    let marker = wrapper_identity::marker();
    bytes[256..256 + marker.len()].copy_from_slice(&marker);
    bytes
}
