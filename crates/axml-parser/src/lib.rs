#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventType {
    StartNamespace,
    EndNamespace,
    StartElement,
    EndElement,
}

const CHUNK_STRING_POOL: u16 = 0x0001;
const CHUNK_XML_START_NAMESPACE: u16 = 0x0100;
const CHUNK_XML_END_NAMESPACE: u16 = 0x0101;
const CHUNK_XML_START_ELEMENT: u16 = 0x0102;
const CHUNK_XML_END_ELEMENT: u16 = 0x0103;
const STRING_POOL_HEADER_SIZE: usize = 28;
const ATTRIBUTE_SIZE: usize = 20;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct ChunkHeader {
    ty: u16,
    header_size: u16,
    size: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct StringPoolHeader {
    header: ChunkHeader,
    string_count: u32,
    style_count: u32,
    flags: u32,
    strings_start: u32,
    styles_start: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResValue {
    pub size: u16,
    pub res0: u8,
    pub data_type: u8,
    pub data: u32,
}

impl Default for ResValue {
    fn default() -> Self {
        ResValue {
            size: 0,
            res0: 0,
            data_type: 0,
            data: 0,
        }
    }
}

impl ResValue {
    pub fn is_integer(&self) -> bool {
        self.data_type >= 0x10 && self.data_type <= 0x1f
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct XmlNodeChunkHeader {
    header: ChunkHeader,
    line_number: u32,
    comment: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct NamespaceChunkData {
    prefix: u32,
    url: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct ElementChunkData {
    ns: u32,
    name: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct StartElementChunkData {
    element: ElementChunkData,
    attribute_start: u16,
    attribute_size: u16,
    attribute_count: u16,
    id_index: u16,
    class_index: u16,
    style_index: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct AttributeChunkData {
    ns: u32,
    name: u32,
    raw_value: u32,
    typed_value: ResValue,
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let b = bytes.get(offset..end)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let b = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u16_bounded(bytes: &[u8], offset: usize, end: usize) -> Option<u16> {
    let read_end = offset.checked_add(2)?;
    if read_end > end {
        return None;
    }
    read_u16(bytes, offset)
}

fn read_u32_bounded(bytes: &[u8], offset: usize, end: usize) -> Option<u32> {
    let read_end = offset.checked_add(4)?;
    if read_end > end {
        return None;
    }
    read_u32(bytes, offset)
}

pub struct StringPool<'a> {
    data: &'a [u8],
    offsets_start: usize,
    string_count: u32,
    strings_start: usize,
    strings_end: usize,
    utf8: bool,
}

impl<'a> StringPool<'a> {
    fn empty(data: &'a [u8]) -> Self {
        StringPool {
            data,
            offsets_start: 0,
            string_count: 0,
            strings_start: 0,
            strings_end: 0,
            utf8: false,
        }
    }

    fn new(data: &'a [u8], header_offset: usize) -> Result<Self, &'a str> {
        let ty = read_u16(data, header_offset).ok_or("Truncated string pool header")?;
        if ty != CHUNK_STRING_POOL {
            return Err("Not a string pool chunk");
        }
        let header_size =
            read_u16(data, header_offset + 2).ok_or("Truncated string pool header")? as usize;
        let chunk_size =
            read_u32(data, header_offset + 4).ok_or("Truncated string pool header")? as usize;

        if header_size < STRING_POOL_HEADER_SIZE {
            return Err("Invalid string pool header size");
        }
        if chunk_size < header_size {
            return Err("Invalid string pool chunk size");
        }
        let chunk_end = header_offset
            .checked_add(chunk_size)
            .ok_or("String pool chunk overflow")?;
        if chunk_end > data.len() {
            return Err("Truncated string pool");
        }

        let string_count =
            read_u32(data, header_offset + 8).ok_or("Truncated string pool header")?;
        let _style_count =
            read_u32(data, header_offset + 12).ok_or("Truncated string pool header")?;
        let flags = read_u32(data, header_offset + 16).ok_or("Truncated string pool header")?;
        let strings_start_rel =
            read_u32(data, header_offset + 20).ok_or("Truncated string pool header")? as usize;
        let _styles_start_rel =
            read_u32(data, header_offset + 24).ok_or("Truncated string pool header")?;

        let offsets_start = header_offset
            .checked_add(header_size)
            .ok_or("String pool offset table overflow")?;
        let offsets_bytes = (string_count as usize)
            .checked_mul(4)
            .ok_or("String pool offset table overflow")?;
        let offsets_end = offsets_start
            .checked_add(offsets_bytes)
            .ok_or("String pool offset table overflow")?;
        if offsets_end > chunk_end {
            return Err("String pool offset table out of bounds");
        }

        let strings_start = header_offset
            .checked_add(strings_start_rel)
            .ok_or("String pool strings start overflow")?;
        if strings_start > chunk_end {
            return Err("String pool strings start out of bounds");
        }

        let utf8 = (flags & (1 << 8)) != 0;
        Ok(StringPool {
            data,
            offsets_start,
            string_count,
            strings_start,
            strings_end: chunk_end,
            utf8,
        })
    }

    fn get_string_at_offset(&self, offset: usize) -> String {
        if offset >= self.strings_end {
            return String::new();
        }
        if self.utf8 {
            self.decode_utf8(offset)
        } else {
            self.decode_utf16(offset)
        }
    }

    fn decode_utf8(&self, offset: usize) -> String {
        let data = match self.data.get(offset..self.strings_end) {
            Some(d) => d,
            None => return String::new(),
        };
        let (_, skip1) = match decode_length_utf8(data) {
            Some(v) => v,
            None => return String::new(),
        };
        let rest1 = match data.get(skip1..) {
            Some(r) => r,
            None => return String::new(),
        };
        let (byte_len, skip2) = match decode_length_utf8(rest1) {
            Some(v) => v,
            None => return String::new(),
        };
        let total_skip = match skip1.checked_add(skip2) {
            Some(s) => s,
            None => return String::new(),
        };
        let body = match data.get(total_skip..) {
            Some(b) => b,
            None => return String::new(),
        };
        let mut end = body.len();
        if byte_len > 0 && byte_len <= body.len() {
            end = byte_len;
        } else if let Some(pos) = body.iter().position(|&b| b == 0) {
            end = pos;
        } else if byte_len < body.len() {
            end = byte_len;
        }
        String::from_utf8_lossy(&body[..end]).to_string()
    }

    fn decode_utf16(&self, offset: usize) -> String {
        let slice = match self.data.get(offset..self.strings_end) {
            Some(s) => s,
            None => return String::new(),
        };
        if slice.len() < 2 {
            return String::new();
        }

        let len_val = match read_u16(slice, 0) {
            Some(v) => v,
            None => return String::new(),
        };
        // The length is the number of UTF-16 code units (excluding the NUL
        // terminator); still stop early on NUL so fixtures that count the
        // terminator are handled too.
        let (len, mut i) = if len_val == 0x7fff {
            if slice.len() < 6 {
                return String::new();
            }
            let v = match read_u32(slice, 2) {
                Some(v) => v as usize,
                None => return String::new(),
            };
            (v, 6)
        } else {
            (len_val as usize, 2)
        };

        let mut s = String::new();
        let mut units_read = 0usize;
        while i + 1 < slice.len() && units_read < len {
            let code_unit = match read_u16(slice, i) {
                Some(v) => v,
                None => break,
            };
            if code_unit == 0 {
                break;
            }
            if (0xd800..=0xdbff).contains(&code_unit) {
                if i + 3 < slice.len() {
                    let low = match read_u16(slice, i + 2) {
                        Some(v) => v,
                        None => 0,
                    };
                    if (0xdc00..=0xdfff).contains(&low) {
                        let cp = 0x10000
                            + (((code_unit as u32) - 0xd800) << 10)
                            + ((low as u32) - 0xdc00);
                        if let Some(c) = char::from_u32(cp) {
                            s.push(c);
                        }
                        i += 4;
                        units_read += 2;
                        continue;
                    }
                }
            }
            if let Some(c) = char::from_u32(code_unit as u32) {
                s.push(c);
            }
            i += 2;
            units_read += 1;
        }
        s
    }

    pub fn get_string(&self, index: u32) -> String {
        if index == 0xffff_ffff {
            return String::new();
        }
        let index = index as usize;
        if index >= self.string_count as usize {
            return String::new();
        }
        let entry_off = match index
            .checked_mul(4)
            .and_then(|o| self.offsets_start.checked_add(o))
        {
            Some(o) => o,
            None => return String::new(),
        };
        let string_offset = match read_u32_bounded(self.data, entry_off, self.strings_end) {
            Some(v) => v as usize,
            None => return String::new(),
        };
        let abs_offset = match self.strings_start.checked_add(string_offset) {
            Some(o) => o,
            None => return String::new(),
        };
        self.get_string_at_offset(abs_offset)
    }
}

fn decode_length_utf8(data: &[u8]) -> Option<(usize, usize)> {
    let first = *data.first()? as usize;
    if first & 0x80 != 0 {
        let second = *data.get(1)? as usize;
        let len = ((first & 0x7f) << 8) | second;
        Some((len, 2))
    } else {
        Some((first, 1))
    }
}

pub struct AXMLFile<'a> {
    data: &'a [u8],
    string_pool: StringPool<'a>,
    document_range: ChunkRange<'a>,
}

impl<'a> AXMLFile<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self, &'a str> {
        if data.len() < 8 {
            return Err("File too small");
        }
        let ty = read_u16(data, 0).ok_or("File too small")?;
        if ty != 3 {
            return Err("Not an AXML file (expected type 3)");
        }
        let header_size = read_u16(data, 2).ok_or("File too small")? as usize;
        let total_size = read_u32(data, 4).ok_or("File too small")? as usize;

        if header_size < 8 {
            return Err("Invalid AXML header size");
        }
        if total_size < header_size {
            return Err("Invalid AXML total size");
        }
        if total_size > data.len() {
            return Err("File truncated");
        }

        let data = &data[..total_size];

        let mut header_offset = header_size;
        let mut string_pool = StringPool::empty(data);

        if header_offset < data.len() {
            if data.len() - header_offset < 8 {
                return Err("Truncated child chunk header");
            }
            let child_type =
                read_u16(data, header_offset).ok_or("Truncated child chunk header")?;
            if child_type == CHUNK_STRING_POOL {
                string_pool = StringPool::new(data, header_offset)?;
                let pool_size = read_u32(data, header_offset + 4)
                    .ok_or("Truncated string pool header")? as usize;
                if pool_size < 8 {
                    return Err("Invalid string pool chunk size");
                }
                header_offset = header_offset
                    .checked_add(pool_size)
                    .ok_or("Chunk offset overflow")?;
                if header_offset > total_size {
                    return Err("String pool exceeds file bounds");
                }
            }
        }

        let doc_range = ChunkRange {
            data,
            begin: header_offset,
            end: total_size,
        };

        Ok(AXMLFile {
            data,
            string_pool,
            document_range: doc_range,
        })
    }

    pub fn string_pool(&self) -> &StringPool<'a> {
        &self.string_pool
    }

    pub fn document_range(&self) -> &ChunkRange<'a> {
        &self.document_range
    }

    pub fn parser(&'a self) -> AXMLParser<'a> {
        AXMLParser {
            data: self.data,
            range: &self.document_range,
            string_pool: &self.string_pool,
            pos: self.document_range.begin,
            first_el: true,
            event_type: EventType::StartElement,
        }
    }
}

pub struct ChunkRange<'a> {
    data: &'a [u8],
    begin: usize,
    end: usize,
}

impl<'a> ChunkRange<'a> {
    pub fn is_empty(&self) -> bool {
        self.begin >= self.end
    }
}

fn read_chunk_header(data: &[u8], offset: usize) -> Option<(u16, u16, u32)> {
    let ty = read_u16(data, offset)?;
    let header_size = read_u16(data, offset.checked_add(2)?)?;
    let size = read_u32(data, offset.checked_add(4)?)?;
    Some((ty, header_size, size))
}

pub struct AXMLParser<'a> {
    data: &'a [u8],
    range: &'a ChunkRange<'a>,
    string_pool: &'a StringPool<'a>,
    pos: usize,
    first_el: bool,
    event_type: EventType,
}

impl<'a> AXMLParser<'a> {
    fn current_chunk_bounds(&self) -> Option<(usize, usize)> {
        let (_, _, size) = read_chunk_header(self.data, self.pos)?;
        let size = size as usize;
        if size < 8 {
            return None;
        }
        let end = self.pos.checked_add(size)?;
        if end > self.range.end || end > self.data.len() {
            return None;
        }
        Some((self.pos, end))
    }

    fn advance_past_current_chunk(&mut self) {
        if let Some((_, end)) = self.current_chunk_bounds() {
            self.pos = end;
            return;
        }
        if let Some((_, _, size)) = read_chunk_header(self.data, self.pos) {
            if size >= 8 {
                if let Some(next) = self.pos.checked_add(size as usize) {
                    if next <= self.range.end && next <= self.data.len() {
                        self.pos = next;
                        return;
                    }
                }
            }
        }
        self.pos = self.range.end;
    }

    fn advance_to_event(&mut self) -> bool {
        while self.pos < self.range.end {
            let (ty, _, size) = match read_chunk_header(self.data, self.pos) {
                Some(h) => h,
                None => {
                    self.pos = self.range.end;
                    return false;
                }
            };
            let size = size as usize;
            if size < 8 {
                self.pos = self.range.end;
                return false;
            }
            let next = match self.pos.checked_add(size) {
                Some(n) if n <= self.range.end && n <= self.data.len() => n,
                _ => {
                    self.pos = self.range.end;
                    return false;
                }
            };
            let event = match ty {
                CHUNK_XML_START_NAMESPACE => Some(EventType::StartNamespace),
                CHUNK_XML_END_NAMESPACE => Some(EventType::EndNamespace),
                CHUNK_XML_START_ELEMENT => Some(EventType::StartElement),
                CHUNK_XML_END_ELEMENT => Some(EventType::EndElement),
                _ => None,
            };
            if let Some(event) = event {
                self.event_type = event;
                return true;
            }
            self.pos = next;
        }
        false
    }

    pub fn next(&mut self) -> bool {
        if self.first_el {
            self.first_el = false;
        } else {
            self.advance_past_current_chunk();
        }
        self.advance_to_event()
    }

    pub fn event_type(&self) -> EventType {
        self.event_type
    }

    fn get_node_offset(&self) -> Option<usize> {
        let (_, header_size, _) = read_chunk_header(self.data, self.pos)?;
        let header_size = header_size as usize;
        if header_size < 8 {
            return None;
        }
        let (_, end) = self.current_chunk_bounds()?;
        let offset = self.pos.checked_add(header_size)?;
        if offset > end {
            return None;
        }
        Some(offset)
    }

    fn current_chunk_end(&self) -> Option<usize> {
        self.current_chunk_bounds().map(|(_, end)| end)
    }

    pub fn get_namespace_prefix(&self) -> String {
        let offset = match self.get_node_offset() {
            Some(o) => o,
            None => return String::new(),
        };
        let end = match self.current_chunk_end() {
            Some(e) => e,
            None => return String::new(),
        };
        let prefix = read_u32_bounded(self.data, offset, end).unwrap_or(0xffff_ffff);
        self.string_pool.get_string(prefix)
    }

    pub fn get_namespace_url(&self) -> String {
        let offset = match self.get_node_offset() {
            Some(o) => o,
            None => return String::new(),
        };
        let end = match self.current_chunk_end() {
            Some(e) => e,
            None => return String::new(),
        };
        let url = match offset
            .checked_add(4)
            .and_then(|o| read_u32_bounded(self.data, o, end))
        {
            Some(v) => v,
            None => 0xffff_ffff,
        };
        self.string_pool.get_string(url)
    }

    pub fn get_element_ns(&self) -> String {
        let offset = match self.get_node_offset() {
            Some(o) => o,
            None => return String::new(),
        };
        let end = match self.current_chunk_end() {
            Some(e) => e,
            None => return String::new(),
        };
        let ns = read_u32_bounded(self.data, offset, end).unwrap_or(0xffff_ffff);
        self.string_pool.get_string(ns)
    }

    pub fn get_element_name(&self) -> String {
        let offset = match self.get_node_offset() {
            Some(o) => o,
            None => return String::new(),
        };
        let end = match self.current_chunk_end() {
            Some(e) => e,
            None => return String::new(),
        };
        let name = match offset
            .checked_add(4)
            .and_then(|o| read_u32_bounded(self.data, o, end))
        {
            Some(v) => v,
            None => 0xffff_ffff,
        };
        self.string_pool.get_string(name)
    }

    pub fn get_element_attribute_count(&self) -> usize {
        let offset = match self.get_node_offset() {
            Some(o) => o,
            None => return 0,
        };
        let end = match self.current_chunk_end() {
            Some(e) => e,
            None => return 0,
        };
        let attr_start = match offset
            .checked_add(8)
            .and_then(|o| read_u16_bounded(self.data, o, end))
        {
            Some(v) => v as usize,
            None => return 0,
        };
        let attr_count = match offset
            .checked_add(12)
            .and_then(|o| read_u16_bounded(self.data, o, end))
        {
            Some(v) => v as usize,
            None => return 0,
        };
        let attr_base = match offset.checked_add(attr_start) {
            Some(o) if o <= end => o,
            _ => return 0,
        };
        let available = (end - attr_base) / ATTRIBUTE_SIZE;
        attr_count.min(available)
    }

    pub fn get_element_attribute_ns(&self, i: usize) -> String {
        match self.get_element_attribute(i) {
            Some(attr) => self.string_pool.get_string(attr.ns),
            None => String::new(),
        }
    }

    pub fn get_element_attribute_name(&self, i: usize) -> String {
        match self.get_element_attribute(i) {
            Some(attr) => self.string_pool.get_string(attr.name),
            None => String::new(),
        }
    }

    pub fn get_element_attribute_raw_value(&self, i: usize) -> String {
        match self.get_element_attribute(i) {
            Some(attr) => self.string_pool.get_string(attr.raw_value),
            None => String::new(),
        }
    }

    pub fn get_element_attribute_typed_value(&self, i: usize) -> ResValue {
        match self.get_element_attribute(i) {
            Some(attr) => attr.typed_value,
            None => ResValue::default(),
        }
    }

    fn get_element_attribute(&self, i: usize) -> Option<AttributeChunkData> {
        let offset = self.get_node_offset()?;
        let end = self.current_chunk_end()?;
        let attr_start = offset
            .checked_add(8)
            .and_then(|o| read_u16_bounded(self.data, o, end))? as usize;
        let attr_count = offset
            .checked_add(12)
            .and_then(|o| read_u16_bounded(self.data, o, end))? as usize;
        if i >= attr_count {
            return None;
        }
        let attr_base = offset.checked_add(attr_start)?;
        let attr_offset = attr_base.checked_add(i.checked_mul(ATTRIBUTE_SIZE)?)?;
        let attr_end = attr_offset.checked_add(ATTRIBUTE_SIZE)?;
        if attr_end > end {
            return None;
        }
        let ns = read_u32_bounded(self.data, attr_offset, end)?;
        let name = read_u32_bounded(self.data, attr_offset.checked_add(4)?, end)?;
        let raw_value = read_u32_bounded(self.data, attr_offset.checked_add(8)?, end)?;
        let size = read_u16_bounded(self.data, attr_offset.checked_add(12)?, end)?;
        let res0 = *self.data.get(attr_offset.checked_add(14)?)?;
        let data_type = *self.data.get(attr_offset.checked_add(15)?)?;
        let data = read_u32_bounded(self.data, attr_offset.checked_add(16)?, end)?;
        Some(AttributeChunkData {
            ns,
            name,
            raw_value,
            typed_value: ResValue {
                size,
                res0,
                data_type,
                data,
            },
        })
    }
}
