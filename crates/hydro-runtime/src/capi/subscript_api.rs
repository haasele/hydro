//! `obj[index]` and `obj[start:stop:step]` for the builtin sequences that
//! extensions reach through `PyObject_GetItem`.
//!
//! The shim types publish no `mp_subscript`, so their payload is read
//! directly. Results and error text follow the CPython 3.14 types. A
//! `memoryview` is supported for one-dimensional byte views with step 1; any
//! other layout raises `NotImplementedError` instead of returning wrong data.

use std::ffi::CStr;
use std::ptr;

use super::buffer::{PyBuffer_Release, PyObject_GetBuffer, Py_buffer, PYBUF_FORMAT, PYBUF_STRIDES};
use super::*;

/// What a key selects from a sequence of a known length.
enum Selection {
    Item(usize),
    Slice {
        start: isize,
        step: isize,
        count: usize,
    },
}

impl Selection {
    /// Resolves `key` against `length`; the error is already set on `None`.
    fn resolve(key: *mut ShimObject, length: usize, type_name: &str) -> Option<Self> {
        let signed = py_ssize_of(length);
        if matches!(kind_ref(key), Some(ShimKind::Slice { .. })) {
            let (mut start, mut stop, mut step) = (0, 0, 0);
            if PySlice_Unpack(key, &mut start, &mut stop, &mut step) != 0 {
                return None;
            }
            let count = PySlice_AdjustIndices(signed, &mut start, &mut stop, step);
            return Some(Self::Slice {
                start,
                step,
                count: usize::try_from(count).unwrap_or(0),
            });
        }
        if types::PyIndex_Check(key) == 0 {
            let message = match type_name {
                "memoryview" => "TypeError: memoryview: invalid slice key".to_string(),
                "bytes" => format!(
                    "TypeError: byte indices must be integers or slices, not {}",
                    object_type_name(key)
                ),
                "str" => format!(
                    "TypeError: string indices must be integers, not '{}'",
                    object_type_name(key)
                ),
                _ => format!(
                    "TypeError: {type_name} indices must be integers or slices, not {}",
                    object_type_name(key)
                ),
            };
            set_error(message);
            return None;
        }
        let index = types::PyNumber_Index(key);
        if index.is_null() {
            return None;
        }
        let value = as_int(index);
        dec_ref(index);
        let resolved = value.ok().and_then(|value| {
            let value = isize::try_from(value).ok()?;
            let value = if value < 0 { value + signed } else { value };
            usize::try_from(value).ok().filter(|value| *value < length)
        });
        if resolved.is_none() {
            set_error(match type_name {
                "str" => "IndexError: string index out of range".to_string(),
                "bytes" => "IndexError: index out of range".to_string(),
                "memoryview" => "IndexError: index out of bounds on dimension 1".to_string(),
                _ => format!("IndexError: {type_name} index out of range"),
            });
        }
        resolved.map(Self::Item)
    }
}

/// The selected elements of `items`, in order.
fn pick<T: Copy>(items: &[T], start: isize, step: isize, count: usize) -> Vec<T> {
    let mut picked = Vec::with_capacity(count);
    let mut position = start;
    for _ in 0..count {
        let item = usize::try_from(position)
            .ok()
            .and_then(|index| items.get(index));
        picked.extend(item);
        // The step past the last element may leave the `isize` range.
        position = position.wrapping_add(step);
    }
    picked
}

/// New references to the selected slots of a list or tuple.
fn pick_slots(items: &[usize], start: isize, step: isize, count: usize) -> Vec<usize> {
    let picked = pick(items, start, step, count);
    for &item in &picked {
        inc_ref(item as *mut ShimObject);
    }
    picked
}

fn slot_item(items: &[usize], index: usize) -> *mut ShimObject {
    let item = items[index] as *mut ShimObject;
    if item.is_null() {
        set_error("SystemError: sequence item is uninitialized");
    } else {
        inc_ref(item);
    }
    item
}

/// `view[key]` for a one-dimensional byte view.
fn memoryview_subscript(object: *mut ShimObject, key: *mut ShimObject) -> *mut ShimObject {
    // SAFETY: an all-zero `Py_buffer` is the documented empty state.
    let mut view: Py_buffer = unsafe { std::mem::zeroed() };
    if PyObject_GetBuffer(object, &mut view, PYBUF_FORMAT | PYBUF_STRIDES) != 0 {
        return ptr::null_mut();
    }
    // SAFETY: a non-NULL format is a NUL-terminated string of the exporter.
    let is_byte =
        view.format.is_null() || unsafe { CStr::from_ptr(view.format) }.to_bytes() == b"B";
    let step = if view.strides.is_null() {
        1
    } else {
        // SAFETY: the exporter publishes `ndim` strides.
        unsafe { *view.strides }
    };
    if !is_byte || view.ndim != 1 || view.itemsize != 1 || step != 1 {
        PyBuffer_Release(&mut view);
        set_error(
            "NotImplementedError: memoryview: only one-dimensional byte views can be indexed",
        );
        return ptr::null_mut();
    }
    let selection = Selection::resolve(key, usize::try_from(view.len).unwrap_or(0), "memoryview");
    match selection {
        Some(Selection::Item(index)) => {
            // SAFETY: `index` is below `len`, the readable bytes at `buf`.
            let byte = unsafe { *(view.buf as *const u8).add(index) };
            PyBuffer_Release(&mut view);
            new_int(i64::from(byte))
        }
        Some(Selection::Slice {
            start,
            step: 1,
            count,
        }) => {
            // The slice shares the memory and keeps `object` alive through
            // `view.obj`, which `PyObject_GetBuffer` acquired above.
            // SAFETY: `start` is at most `len`.
            view.buf = unsafe { (view.buf as *mut u8).offset(start) }.cast();
            view.len = py_ssize_of(count);
            view.shape = &mut view.len;
            view.strides = &mut view.itemsize;
            memoryview_over(&view)
        }
        Some(Selection::Slice { .. }) => {
            PyBuffer_Release(&mut view);
            set_error("NotImplementedError: memoryview: slices with a step are not supported");
            ptr::null_mut()
        }
        None => {
            PyBuffer_Release(&mut view);
            ptr::null_mut()
        }
    }
}

/// `object[key]` of a builtin sequence, or `None` for every other object.
/// A NULL result has its error set.
pub(super) fn sequence_subscript(
    object: *mut ShimObject,
    key: *mut ShimObject,
) -> Option<*mut ShimObject> {
    let kind = kind_ref(object)?;
    let (length, name) = match kind {
        ShimKind::List(items) => (items.len(), "list"),
        ShimKind::Tuple(items) => (items.len(), "tuple"),
        ShimKind::Bytes { data } => (data.len(), "bytes"),
        ShimKind::ByteArray { data, .. } => (data.len(), "bytearray"),
        ShimKind::Str {
            text, raw: None, ..
        } => (text.chars().count(), "str"),
        ShimKind::MemoryView { .. } => return Some(memoryview_subscript(object, key)),
        _ => return None,
    };
    let Some(selection) = Selection::resolve(key, length, name) else {
        return Some(ptr::null_mut());
    };
    Some(match (kind, selection) {
        (ShimKind::List(items), Selection::Item(index)) => slot_item(items, index),
        (ShimKind::List(items), Selection::Slice { start, step, count }) => {
            new_object(ShimKind::List(pick_slots(items, start, step, count)))
        }
        (ShimKind::Tuple(items), Selection::Item(index)) => slot_item(items, index),
        (ShimKind::Tuple(items), Selection::Slice { start, step, count }) => {
            new_tuple(pick_slots(items, start, step, count))
        }
        (ShimKind::Bytes { data }, Selection::Item(index)) => new_int(i64::from(data[index])),
        (ShimKind::Bytes { data }, Selection::Slice { start, step, count }) => {
            new_bytes(pick(data, start, step, count))
        }
        (ShimKind::ByteArray { data, .. }, Selection::Item(index)) => {
            new_int(i64::from(data[index]))
        }
        (ShimKind::ByteArray { data, .. }, Selection::Slice { start, step, count }) => {
            bytes_api::new_bytearray(pick(data, start, step, count))
        }
        (ShimKind::Str { text, .. }, Selection::Item(index)) => {
            new_str(text.chars().skip(index).take(1).collect())
        }
        (ShimKind::Str { text, .. }, Selection::Slice { start, step, count }) => {
            let characters: Vec<char> = text.chars().collect();
            new_str(pick(&characters, start, step, count).into_iter().collect())
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::bytes_api::{PyByteArray_FromObject, PyBytes_FromObject};
    use super::*;

    fn bytes(data: &[u8]) -> *mut ShimObject {
        new_bytes(data)
    }

    /// `object[start:stop:step]`; `None` leaves a bound open.
    fn slice(object: *mut ShimObject, [start, stop, step]: [Option<i64>; 3]) -> *mut ShimObject {
        let parts = [start, stop, step].map(|part| part.map_or(ptr::null_mut(), new_int));
        let key = PySlice_New(parts[0], parts[1], parts[2]);
        for part in parts.into_iter().filter(|part| !part.is_null()) {
            dec_ref(part);
        }
        let result = types::PyObject_GetItem(object, key);
        dec_ref(key);
        result
    }

    fn item(object: *mut ShimObject, index: i64) -> *mut ShimObject {
        let key = new_int(index);
        let result = types::PyObject_GetItem(object, key);
        dec_ref(key);
        result
    }

    /// `repr()` of an owned result, or its error.
    fn shown(object: *mut ShimObject) -> String {
        if object.is_null() {
            return take_error().unwrap_or_default();
        }
        let text = shim_repr(object);
        dec_ref(object);
        text
    }

    #[test]
    fn builtin_sequences_take_items_and_slices() {
        let data = bytes(b"abcdef");
        assert_eq!(shown(slice(data, [Some(1), Some(3), None])), "b'bc'");
        assert_eq!(shown(slice(data, [None, None, Some(-2)])), "b'fdb'");
        assert_eq!(shown(slice(data, [Some(4), Some(99), None])), "b'ef'");
        assert_eq!(shown(slice(data, [None, None, Some(i64::MAX)])), "b'a'");
        assert_eq!(shown(item(data, -1)), "102");
        assert_eq!(shown(item(data, 6)), "IndexError: index out of range");
        assert_eq!(
            shown(slice(data, [None, None, Some(0)])),
            "ValueError: slice step cannot be zero"
        );
        let array = PyByteArray_FromObject(data);
        assert_eq!(
            shown(slice(array, [Some(1), Some(3), None])),
            "bytearray(b'bc')"
        );
        dec_ref(array);

        let text = new_str("häuser".to_string());
        assert_eq!(shown(slice(text, [Some(1), Some(3), None])), "'äu'");
        assert_eq!(shown(item(text, 1)), "'ä'");
        assert_eq!(
            shown(types::PyObject_GetItem(data, text)),
            "TypeError: byte indices must be integers or slices, not str"
        );
        dec_ref(text);

        let list = PyList_New(0);
        for value in 0..4 {
            let number = new_int(value);
            PyList_Append(list, number);
            dec_ref(number);
        }
        assert_eq!(shown(slice(list, [Some(1), None, Some(2)])), "[1, 3]");
        assert_eq!(shown(item(list, -4)), "0");
        assert_eq!(shown(item(list, 4)), "IndexError: list index out of range");
        let tuple = PyList_AsTuple(list);
        assert_eq!(shown(slice(tuple, [None, Some(2), None])), "(0, 1)");
        dec_ref(tuple);
        dec_ref(list);
        dec_ref(data);
    }

    #[test]
    fn a_memoryview_slice_shares_the_memory_of_its_source() {
        let data = bytes(b"abcdef");
        let view = PyMemoryView_FromObject(data);
        let part = slice(view, [Some(1), Some(5), None]);
        assert!(!part.is_null(), "{:?}", take_error());
        // Only the slices keep the memory alive from here on.
        dec_ref(view);
        dec_ref(data);
        assert_eq!(shown(item(part, 0)), "98");
        let inner = slice(part, [Some(1), None, None]);
        dec_ref(part);
        let copy = PyBytes_FromObject(inner);
        assert_eq!(shown(copy), "b'cde'");
        assert_eq!(
            shown(item(inner, 3)),
            "IndexError: index out of bounds on dimension 1"
        );
        assert_eq!(
            shown(slice(inner, [None, None, Some(2)])),
            "NotImplementedError: memoryview: slices with a step are not supported"
        );
        dec_ref(inner);
    }
}
