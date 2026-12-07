use std::{mem::size_of, ptr};

use windows_sys::Win32::System::Performance::{
    PdhGetFormattedCounterArrayW, PDH_CSTATUS_INVALID_DATA, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_HCOUNTER, PDH_MORE_DATA,
};

const _: () = assert!(align_of::<u64>() >= align_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
const _: () = assert!(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>().is_multiple_of(align_of::<u16>()));

pub(super) struct FormattedCounterArray<'a> {
    items: &'a [PDH_FMT_COUNTERVALUE_ITEM_W],
    names: &'a [u16],
}

impl<'a> FormattedCounterArray<'a> {
    /// # Safety
    /// The counter belongs to a live PDH query for the duration of the read.
    pub(super) unsafe fn read(
        counter: PDH_HCOUNTER,
        format: u32,
        buffer: &'a mut Vec<u64>,
    ) -> Result<Option<Self>, u32> {
        let mut byte_count = 0;
        let mut item_count = 0;
        // SAFETY: The caller owns the live counter. A null buffer asks PDH for its size.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                format,
                &mut byte_count,
                &mut item_count,
                ptr::null_mut(),
            )
        };
        match status {
            0 | PDH_CSTATUS_INVALID_DATA => return Ok(None),
            PDH_MORE_DATA if byte_count != 0 => (),
            status => return Err(status),
        }

        let words = (byte_count as usize).div_ceil(size_of::<u64>());
        buffer.clear();
        buffer.resize(words, 0);
        // SAFETY: The counter remains live and the aligned buffer covers the requested bytes.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                format,
                &mut byte_count,
                &mut item_count,
                buffer.as_mut_ptr().cast(),
            )
        };
        match status {
            0 => Ok(Self::new(buffer, byte_count, item_count)),
            PDH_CSTATUS_INVALID_DATA => Ok(None),
            status => Err(status),
        }
    }

    fn new(buffer: &'a [u64], byte_count: u32, item_count: u32) -> Option<Self> {
        let byte_count = byte_count as usize;
        let item_count = item_count as usize;
        let array_bytes = item_count.checked_mul(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>())?;
        if array_bytes > byte_count || byte_count > size_of_val(buffer) {
            return None;
        }
        let base = buffer.as_ptr();
        // SAFETY: The initialized, aligned storage contains the checked item prefix.
        // The integer, union and raw pointer fields accept all bit patterns.
        let items = unsafe {
            std::slice::from_raw_parts(base.cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(), item_count)
        };
        // SAFETY: The name region starts at the end of the aligned item prefix and contains
        // only complete UTF-16 units within the initialized bytes returned by PDH.
        let names = unsafe {
            std::slice::from_raw_parts(
                base.cast::<u8>().add(array_bytes).cast::<u16>(),
                (byte_count - array_bytes) / size_of::<u16>(),
            )
        };
        Some(Self { items, names })
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = (&[u16], &PDH_FMT_COUNTERVALUE)> {
        self.items.iter().filter_map(|item| {
            let name = bounded_name(item.szName, self.names)?;
            Some((name, &item.FmtValue))
        })
    }
}

fn bounded_name(pointer: *const u16, names: &[u16]) -> Option<&[u16]> {
    let offset = pointer.addr().checked_sub(names.as_ptr().addr())?;
    if !offset.is_multiple_of(size_of::<u16>()) {
        return None;
    }
    let wide = names.get(offset / size_of::<u16>()..)?;
    let len = wide.iter().position(|unit| *unit == 0)?;
    Some(&wide[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_rows_borrow_their_name_and_value_from_one_buffer() {
        const ITEM_WORDS: usize =
            size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>().div_ceil(size_of::<u64>());
        let mut storage = [0u64; ITEM_WORDS + 1];
        let base = storage.as_mut_ptr();
        let name = base.wrapping_add(ITEM_WORDS).cast::<u16>();
        let item = base.cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        let status = windows_sys::Win32::System::Performance::PDH_CSTATUS_NEW_DATA;
        // SAFETY: The aligned prefix fits one item, and its NUL-terminated name is in the last word.
        unsafe {
            (&raw mut (*item).szName).write(name);
            (&raw mut (*item).FmtValue.CStatus).write(status);
            name.write(u16::from(b'x'));
        }
        let bytes = size_of_val(&storage) as u32;
        let table = FormattedCounterArray::new(&storage, bytes, 1).expect("one complete item");
        let mut rows = table.rows();
        let (name, value) = rows.next().expect("the item has a valid name");
        assert_eq!(name, [u16::from(b'x')]);
        assert_eq!(value.CStatus, status);
        assert!(rows.next().is_none());
    }

    #[test]
    fn formatted_names_are_borrowed_only_from_the_returned_string_region() {
        let storage = [0, u16::from(b'x'), 0, 7];
        let names = &storage[1..3];
        let name = names.as_ptr();
        assert_eq!(
            bounded_name(name, names),
            Some([u16::from(b'x')].as_slice())
        );
        let before_names = storage.as_ptr();
        let unaligned = name.cast::<u8>().wrapping_add(1).cast::<u16>();
        let end = name.wrapping_add(names.len());
        for invalid in [before_names, unaligned, end] {
            assert!(bounded_name(invalid, names).is_none());
        }
        assert!(bounded_name(name, &names[..1]).is_none());

        let buffer = [0u64; 2];
        let byte_count = size_of_val(&buffer);
        assert!(FormattedCounterArray::new(&buffer, byte_count as u32, 1).is_none());
        assert!(FormattedCounterArray::new(&buffer, byte_count as u32 + 1, 0).is_none());
    }
}
