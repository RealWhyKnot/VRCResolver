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
    pub(super) fn push(&mut self, chunk: &[u8], lines: &mut Vec<Vec<u8>>) {
        let mut chunk = chunk;
        if !self.started {
            let have = self.buffer.len() + chunk.len();
            if have < BOM.len() && BOM.starts_with(&[self.buffer.as_slice(), chunk].concat()) {
                self.buffer.extend_from_slice(chunk);
                return;
            }
            self.started = true;
            let mut head = std::mem::take(&mut self.buffer);
            head.extend_from_slice(chunk);
            let body = head.strip_prefix(BOM).unwrap_or(&head).to_vec();
            self.scan(&body, lines);
            return;
        }
        if self.skip_lf {
            self.skip_lf = false;
            if let Some(rest) = chunk.strip_prefix(b"\n") {
                chunk = rest;
            }
        }
        self.scan(chunk, lines);
    }

    fn scan(&mut self, mut chunk: &[u8], lines: &mut Vec<Vec<u8>>) {
        while let Some(index) = chunk
            .iter()
            .position(|byte| *byte == b'\r' || *byte == b'\n')
        {
            let mut line = std::mem::take(&mut self.buffer);
            line.extend_from_slice(&chunk[..index]);
            lines.push(line);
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

    pub(super) fn finish(&mut self, lines: &mut Vec<Vec<u8>>) {
        if !self.started {
            self.started = true;
            let head = std::mem::take(&mut self.buffer);
            if head.as_slice() != BOM && !head.is_empty() {
                self.scan(&head, lines);
            }
        }
        if !self.buffer.is_empty() {
            lines.push(std::mem::take(&mut self.buffer));
        }
    }
}
