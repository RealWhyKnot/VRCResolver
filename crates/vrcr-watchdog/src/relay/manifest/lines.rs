const BOM: &[u8] = b"\xEF\xBB\xBF";

pub(super) fn read_lines(content: &str) -> impl Iterator<Item = &str> {
    let mut rest = content;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        match rest.find(['\r', '\n']) {
            Some(index) => {
                let line = &rest[..index];
                let skip = if rest[index..].starts_with("\r\n") {
                    2
                } else {
                    1
                };
                rest = &rest[index + skip..];
                Some(line)
            }
            None => {
                let line = rest;
                rest = "";
                Some(line)
            }
        }
    })
}

#[derive(Default)]
pub(super) struct LineSplitter {
    buffer: Vec<u8>,
    started: bool,
    skip_lf: bool,
}

impl LineSplitter {
    pub(super) fn push_each(&mut self, chunk: &[u8], mut on_line: impl FnMut(&[u8])) {
        let mut chunk = chunk;
        if !self.started {
            let have = self.buffer.len() + chunk.len();
            if have < BOM.len()
                && BOM.starts_with(&self.buffer)
                && BOM[self.buffer.len()..].starts_with(chunk)
            {
                self.buffer.extend_from_slice(chunk);
                return;
            }
            self.started = true;
            if self.buffer.is_empty() {
                chunk = chunk.strip_prefix(BOM).unwrap_or(chunk);
                self.scan_each(chunk, &mut on_line);
                return;
            }
            let mut head = std::mem::take(&mut self.buffer);
            head.extend_from_slice(chunk);
            let body = head.strip_prefix(BOM).unwrap_or(&head);
            self.scan_each(body, &mut on_line);
            return;
        }
        if self.skip_lf {
            self.skip_lf = false;
            if let Some(rest) = chunk.strip_prefix(b"\n") {
                chunk = rest;
            }
        }
        self.scan_each(chunk, &mut on_line);
    }

    fn scan_each(&mut self, mut chunk: &[u8], on_line: &mut impl FnMut(&[u8])) {
        while let Some(index) = memchr::memchr2(b'\r', b'\n', chunk) {
            if self.buffer.is_empty() {
                on_line(&chunk[..index]);
            } else {
                self.buffer.extend_from_slice(&chunk[..index]);
                on_line(&self.buffer);
                self.buffer.clear();
            }
            let was_cr = chunk[index] == b'\r';
            chunk = &chunk[index + 1..];
            if was_cr {
                match chunk.first() {
                    Some(b'\n') => chunk = &chunk[1..],
                    Some(_) => {}
                    None => self.skip_lf = true,
                }
            }
        }
        self.buffer.extend_from_slice(chunk);
    }

    pub(super) fn finish_each(&mut self, mut on_line: impl FnMut(&[u8])) {
        if !self.started {
            self.started = true;
            let head = std::mem::take(&mut self.buffer);
            if head.as_slice() != BOM && !head.is_empty() {
                self.scan_each(&head, &mut on_line);
            }
        }
        if !self.buffer.is_empty() {
            on_line(&self.buffer);
            self.buffer.clear();
        }
    }
}
