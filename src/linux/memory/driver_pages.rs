use std::fs;

const TARGET_LIBS: [&str; 2] = ["libnvidia-gpucomp.so", "libnvrtc.so"];

pub fn trim() {
    let Ok(smaps) = fs::read_to_string("/proc/self/smaps") else {
        return;
    };

    let mut current: Option<Mapping<'_>> = None;
    for line in smaps.lines() {
        if is_mapping_header(line) {
            if let Some(mapping) = current.take() {
                release(mapping);
            }
            current = parse_header(line);
            continue;
        }

        let Some(mapping) = current.as_mut() else {
            continue;
        };
        if let Some(value) = smaps_kb(line, "Anonymous:") {
            mapping.anonymous_kb = value;
        } else if let Some(value) = smaps_kb(line, "Private_Dirty:") {
            mapping.private_dirty_kb = value;
        } else if let Some(value) = smaps_kb(line, "Shared_Dirty:") {
            mapping.shared_dirty_kb = value;
        }
    }

    if let Some(mapping) = current {
        release(mapping);
    }
}

struct Mapping<'a> {
    start: usize,
    end: usize,
    perms: &'a str,
    path: &'a str,
    anonymous_kb: u64,
    private_dirty_kb: u64,
    shared_dirty_kb: u64,
}

fn is_mapping_header(line: &str) -> bool {
    line.starts_with(|c: char| c.is_ascii_hexdigit()) && line.contains('-')
}

fn parse_header(line: &str) -> Option<Mapping<'_>> {
    let mut fields = line.split_whitespace();
    let (start, end) = fields.next()?.split_once('-')?;
    let start = usize::from_str_radix(start, 16).ok()?;
    let end = usize::from_str_radix(end, 16).ok()?;
    let perms = fields.next()?;
    let path = fields.nth(3).unwrap_or_default();

    Some(Mapping {
        start,
        end,
        perms,
        path,
        anonymous_kb: 0,
        private_dirty_kb: 0,
        shared_dirty_kb: 0,
    })
}

fn smaps_kb(line: &str, key: &str) -> Option<u64> {
    line.strip_prefix(key)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn release(mapping: Mapping<'_>) {
    let is_driver = TARGET_LIBS.iter().any(|lib| mapping.path.contains(lib));
    let is_read_only = mapping.perms.starts_with("r-x") || mapping.perms.starts_with("r--");
    let is_clean =
        mapping.anonymous_kb == 0 && mapping.private_dirty_kb == 0 && mapping.shared_dirty_kb == 0;

    if is_driver && is_read_only && is_clean && mapping.end > mapping.start {
        unsafe {
            libc::madvise(
                mapping.start as *mut libc::c_void,
                mapping.end - mapping.start,
                libc::MADV_DONTNEED,
            );
        }
    }
}
