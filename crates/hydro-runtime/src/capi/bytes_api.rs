//! `bytes`/`bytearray` construction from arbitrary objects and contiguous
//! `memoryview` access for the CPython 3.14 host surface.
//!
//! Semantics follow `Objects/bytesobject.c`, `Objects/bytearrayobject.c` and
//! `Objects/memoryobject.c`, including the error text. As everywhere in this
//! host, `int` items come from the 64-bit model; an object whose only integer
//! protocol is a Python-level `__index__` is reported as not interpretable.

#![allow(non_snake_case)]

use std::os::raw::{c_char, c_int};
use std::ptr;

use super::buffer::{
    PyBuffer_IsContiguous, PyBuffer_Release, PyObject_CheckBuffer, PyObject_GetBuffer, Py_buffer,
    PYBUF_FORMAT, PYBUF_INDIRECT, PYBUF_READ, PYBUF_WRITE,
};
use super::*;

/// `PyBUF_FULL_RO`: any layout, read-only allowed.
const PYBUF_FULL_RO: c_int = PYBUF_INDIRECT | PYBUF_FORMAT;

/// Copies `view` into one block, the last axis varying fastest (`'C'`) or the
/// first one (`'F'`).
fn copy_view(view: &Py_buffer, fortran: bool) -> Result<Vec<u8>, String> {
    let too_large = || "MemoryError: cannot allocate the buffer copy".to_string();
    let length = usize::try_from(view.len).map_err(|_| too_large())?;
    let mut data = Vec::new();
    data.try_reserve_exact(length).map_err(|_| too_large())?;
    if length == 0 {
        return Ok(data);
    }
    let order = if fortran { b'F' } else { b'C' };
    // One axis has only one order, but only a unit stride is a single block.
    if PyBuffer_IsContiguous(view, order as c_char) != 0 {
        // SAFETY: a contiguous view publishes `len` readable bytes at `buf`.
        data.extend_from_slice(unsafe {
            std::slice::from_raw_parts(view.buf as *const u8, length)
        });
        return Ok(data);
    }
    let axes = usize::try_from(view.ndim).unwrap_or(0);
    let item = usize::try_from(view.itemsize).unwrap_or(0);
    if axes == 0 || item == 0 || view.shape.is_null() || view.strides.is_null() {
        return Err("BufferError: the buffer has no shape or strides".to_string());
    }
    // SAFETY: the exporter publishes `ndim` entries in both arrays, and in
    // `suboffsets` when it is set.
    let (shape, strides, suboffsets) = unsafe {
        (
            std::slice::from_raw_parts(view.shape, axes),
            std::slice::from_raw_parts(view.strides, axes),
            (!view.suboffsets.is_null()).then(|| std::slice::from_raw_parts(view.suboffsets, axes)),
        )
    };
    let mut index = vec![0isize; axes];
    while data.len() + item <= length {
        let mut pointer = view.buf as *const u8;
        for axis in 0..axes {
            // SAFETY: `index` stays below `shape`, so every step lands on
            // memory the exporter describes; a non-negative suboffset means the
            // address holds a pointer to follow (PEP 3118).
            unsafe {
                pointer = pointer.offset(strides[axis] * index[axis]);
                if let Some(offset) = suboffsets.map(|offsets| offsets[axis]).filter(|o| *o >= 0) {
                    pointer = (pointer as *const *const u8)
                        .read_unaligned()
                        .offset(offset);
                }
            }
        }
        // SAFETY: `pointer` addresses one item of `itemsize` readable bytes.
        data.extend_from_slice(unsafe { std::slice::from_raw_parts(pointer, item) });
        for step in 0..axes {
            let axis = if fortran { step } else { axes - 1 - step };
            index[axis] += 1;
            if index[axis] < shape[axis] {
                break;
            }
            index[axis] = 0;
        }
    }
    Ok(data)
}

/// Bytes of an object that exports a buffer; the error is already set on `None`.
fn buffer_bytes(object: *mut ShimObject) -> Option<Vec<u8>> {
    // SAFETY: an all-zero `Py_buffer` is the documented empty state.
    let mut view: Py_buffer = unsafe { std::mem::zeroed() };
    if PyObject_GetBuffer(object, &mut view, PYBUF_FULL_RO) != 0 {
        return None;
    }
    let copied = copy_view(&view, false);
    PyBuffer_Release(&mut view);
    copied.map_err(set_error).ok()
}

/// The byte an `int` item stands for.
fn item_byte(item: *mut ShimObject, range_error: &str) -> Result<u8, String> {
    let value = match kind_ref(item) {
        Some(ShimKind::Int(value)) => *value,
        Some(ShimKind::Bool(flag)) => i64::from(*flag),
        _ => {
            return Err(format!(
                "TypeError: '{}' object cannot be interpreted as an integer",
                object_type_name(item)
            ))
        }
    };
    u8::try_from(value).map_err(|_| range_error.to_string())
}

/// Bytes of an iterable of integers; the error is already set on `None`.
/// `range_error` names the target type like CPython does.
fn iterable_bytes(object: *mut ShimObject, range_error: &str) -> Option<Vec<u8>> {
    // Lists and tuples are read directly, as in CPython; the ones created
    // through the C API have no `tp_iter` here.
    let slots = match kind_ref(object) {
        Some(ShimKind::List(items)) => Some(items.as_slice()),
        Some(ShimKind::Tuple(items)) => Some(items.as_slice()),
        _ => None,
    };
    if let Some(slots) = slots {
        return slots
            .iter()
            .map(|&item| item_byte(item as *mut ShimObject, range_error))
            .collect::<Result<_, _>>()
            .map_err(set_error)
            .ok();
    }
    let iterator = types::PyObject_GetIter(object);
    if iterator.is_null() {
        return None;
    }
    let mut data = Vec::new();
    loop {
        let item = types::PyIter_Next(iterator);
        if item.is_null() {
            break;
        }
        let byte = item_byte(item, range_error);
        dec_ref(item);
        match byte {
            Ok(byte) => data.push(byte),
            Err(error) => {
                dec_ref(iterator);
                set_error(error);
                return None;
            }
        }
    }
    dec_ref(iterator);
    // Exhaustion may be reported with or without a pending `StopIteration`.
    if error_pending() {
        // SAFETY: the exception class is a live exported singleton.
        if unsafe { PyErr_ExceptionMatches(PyExc_StopIteration) } == 0 {
            return None;
        }
        PyErr_Clear();
    }
    Some(data)
}

fn is_iterable(object: *mut ShimObject) -> bool {
    matches!(
        kind_ref(object),
        Some(ShimKind::List(_) | ShimKind::Tuple(_))
    )
    // SAFETY: every live object has a live type.
    || unsafe { (*type_of(object)).tp_iter != 0 }
}

/// `PyBytes_FromObject`: `bytes` from a buffer or an iterable of integers. An
/// exact `bytes` object is returned itself.
#[no_mangle]
pub extern "C" fn PyBytes_FromObject(object: *mut ShimObject) -> *mut ShimObject {
    if object.is_null() {
        bad_internal_call();
        return ptr::null_mut();
    }
    if matches!(kind_ref(object), Some(ShimKind::Bytes { .. })) {
        inc_ref(object);
        return object;
    }
    let data = if PyObject_CheckBuffer(object) != 0 {
        buffer_bytes(object)
    } else if !matches!(kind_ref(object), Some(ShimKind::Str { .. })) && is_iterable(object) {
        iterable_bytes(object, "ValueError: bytes must be in range(0, 256)")
    } else {
        set_error(format!(
            "TypeError: cannot convert '{}' object to bytes",
            object_type_name(object)
        ));
        None
    };
    data.map_or(ptr::null_mut(), new_bytes)
}

pub(super) fn new_bytearray(data: Vec<u8>) -> *mut ShimObject {
    let mut c_data = data.clone();
    c_data.push(0);
    new_object(ShimKind::ByteArray { data, c_data })
}

/// `PyByteArray_FromObject`: `bytearray(object)`.
#[no_mangle]
pub extern "C" fn PyByteArray_FromObject(object: *mut ShimObject) -> *mut ShimObject {
    if object.is_null() {
        bad_internal_call();
        return ptr::null_mut();
    }
    let data = match kind_ref(object) {
        Some(ShimKind::Str { .. }) => {
            set_error("TypeError: string argument without an encoding");
            None
        }
        // An integer is a length: that many zero bytes.
        Some(ShimKind::Int(count)) => zeroed(*count),
        Some(ShimKind::Bool(flag)) => zeroed(i64::from(*flag)),
        _ if PyObject_CheckBuffer(object) != 0 => buffer_bytes(object),
        _ if is_iterable(object) => {
            iterable_bytes(object, "ValueError: byte must be in range(0, 256)")
        }
        _ => {
            set_error(format!(
                "TypeError: cannot convert '{}' object to bytearray",
                object_type_name(object)
            ));
            None
        }
    };
    data.map_or(ptr::null_mut(), new_bytearray)
}

fn zeroed(count: i64) -> Option<Vec<u8>> {
    let Ok(count) = usize::try_from(count) else {
        set_error("ValueError: negative count");
        return None;
    };
    let mut data = Vec::new();
    if data.try_reserve_exact(count).is_err() {
        set_error("MemoryError: bytearray is too large");
        return None;
    }
    data.resize(count, 0);
    Some(data)
}

/// `PyByteArray_Concat`: a new `bytearray` with the bytes of both buffers.
#[no_mangle]
pub extern "C" fn PyByteArray_Concat(
    left: *mut ShimObject,
    right: *mut ShimObject,
) -> *mut ShimObject {
    if left.is_null() || right.is_null() {
        bad_internal_call();
        return ptr::null_mut();
    }
    if PyObject_CheckBuffer(left) == 0 || PyObject_CheckBuffer(right) == 0 {
        set_error(format!(
            "TypeError: can't concat {} to {}",
            object_type_name(right),
            object_type_name(left)
        ));
        return ptr::null_mut();
    }
    let Some(mut data) = buffer_bytes(left) else {
        return ptr::null_mut();
    };
    let Some(tail) = buffer_bytes(right) else {
        return ptr::null_mut();
    };
    data.extend_from_slice(&tail);
    new_bytearray(data)
}

/// `PyMemoryView_GetContiguous`: a view of `object` in one block. A
/// non-contiguous buffer is copied, which only makes sense for reading.
///
/// The copy is a one-dimensional view of bytes; CPython keeps the shape and
/// format of the source there.
#[no_mangle]
pub extern "C" fn PyMemoryView_GetContiguous(
    object: *mut ShimObject,
    buffertype: c_int,
    order: c_char,
) -> *mut ShimObject {
    if buffertype != PYBUF_READ && buffertype != PYBUF_WRITE {
        bad_internal_call();
        return ptr::null_mut();
    }
    let memory = PyMemoryView_FromObject(object);
    let Some(ShimKind::MemoryView { buffer }) = kind_ref(memory) else {
        return ptr::null_mut();
    };
    let result = {
        let view = buffer.lock();
        let contiguous = |order: u8| PyBuffer_IsContiguous(&*view, order as c_char) != 0;
        let fits = match order as u8 {
            b'A' => contiguous(b'C') || contiguous(b'F'),
            order => contiguous(order),
        };
        if buffertype == PYBUF_WRITE && view.readonly != 0 {
            Err("BufferError: underlying buffer is not writable".to_string())
        } else if fits {
            Ok(None)
        } else if buffertype == PYBUF_WRITE {
            Err(
                "BufferError: writable contiguous buffer requested for a non-contiguous object."
                    .to_string(),
            )
        } else {
            copy_view(&view, order as u8 == b'F').map(Some)
        }
    };
    match result {
        Ok(None) => return memory,
        Ok(Some(data)) => {
            dec_ref(memory);
            let bytes = new_bytes(data);
            let copy = PyMemoryView_FromObject(bytes);
            dec_ref(bytes);
            return copy;
        }
        Err(error) => set_error(error),
    }
    dec_ref(memory);
    ptr::null_mut()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::raw::c_void;

    fn bytes(data: &[u8]) -> *mut ShimObject {
        PyBytes_FromStringAndSize(data.as_ptr() as *const c_char, data.len() as isize)
    }

    fn list(values: &[i64]) -> *mut ShimObject {
        let list = PyList_New(0);
        for value in values {
            let item = PyLong_FromLong(*value);
            PyList_Append(list, item);
            dec_ref(item);
        }
        list
    }

    /// Content of a `bytes`, `bytearray` or `memoryview`.
    fn content(object: *mut ShimObject) -> Vec<u8> {
        assert!(!object.is_null(), "{:?}", take_error());
        let data = buffer_bytes(object).expect("buffer");
        dec_ref(object);
        assert!(take_error().is_none());
        data
    }

    fn error(result: *mut ShimObject) -> String {
        assert!(result.is_null());
        take_error().expect("an error")
    }

    /// A read-only view over borrowed memory with explicit strides.
    fn strided(data: &[u8], shape: &mut [isize], strides: &mut [isize]) -> *mut ShimObject {
        let view = Py_buffer {
            buf: data.as_ptr() as *mut c_void,
            obj: ptr::null_mut(),
            len: shape.iter().product(),
            itemsize: 1,
            readonly: 1,
            ndim: shape.len() as c_int,
            format: c"B".as_ptr() as *mut c_char,
            shape: shape.as_mut_ptr(),
            strides: strides.as_mut_ptr(),
            suboffsets: ptr::null_mut(),
            internal: ptr::null_mut(),
        };
        let source = ptr::addr_of!(view);
        #[allow(clippy::arc_with_non_send_sync)]
        let buffer = Arc::new(MemoryViewBuffer::new(view, source));
        new_object(ShimKind::MemoryView { buffer })
    }

    #[test]
    fn bytes_from_object_accepts_buffers_and_integers() {
        let source = bytes(b"abc");
        let same = PyBytes_FromObject(source);
        assert_eq!(same, source);
        dec_ref(same);
        let array = PyByteArray_FromObject(source);
        assert_eq!(content(PyBytes_FromObject(array)), b"abc");
        dec_ref(array);
        dec_ref(source);

        let numbers = list(&[0, 65, 255]);
        assert_eq!(content(PyBytes_FromObject(numbers)), [0, 65, 255]);
        assert_eq!(content(PyByteArray_FromObject(numbers)), [0, 65, 255]);
        dec_ref(numbers);
        let empty = list(&[]);
        assert_eq!(content(PyBytes_FromObject(empty)), b"");
        dec_ref(empty);
    }

    #[test]
    fn conversion_errors_match_cpython() {
        let wide = list(&[1, 256]);
        assert_eq!(
            error(PyBytes_FromObject(wide)),
            "ValueError: bytes must be in range(0, 256)"
        );
        assert_eq!(
            error(PyByteArray_FromObject(wide)),
            "ValueError: byte must be in range(0, 256)"
        );
        dec_ref(wide);

        let text = PyUnicode_FromString(c"abc".as_ptr());
        assert_eq!(
            error(PyBytes_FromObject(text)),
            "TypeError: cannot convert 'str' object to bytes"
        );
        assert_eq!(
            error(PyByteArray_FromObject(text)),
            "TypeError: string argument without an encoding"
        );
        let words = PyList_New(0);
        PyList_Append(words, text);
        assert_eq!(
            error(PyBytes_FromObject(words)),
            "TypeError: 'str' object cannot be interpreted as an integer"
        );
        dec_ref(words);

        let number = PyFloat_FromDouble(1.5);
        assert_eq!(
            error(PyBytes_FromObject(number)),
            "TypeError: cannot convert 'float' object to bytes"
        );
        assert_eq!(
            error(PyByteArray_FromObject(number)),
            "TypeError: cannot convert 'float' object to bytearray"
        );
        dec_ref(number);
        for function in [PyBytes_FromObject, PyByteArray_FromObject] {
            assert_eq!(
                error(function(ptr::null_mut())),
                "SystemError: bad argument to internal function"
            );
        }

        let source = bytes(b"a");
        assert_eq!(
            error(PyByteArray_Concat(source, text)),
            "TypeError: can't concat str to bytes"
        );
        dec_ref(source);
        dec_ref(text);
    }

    #[test]
    fn a_fresh_bytes_object_is_filled_in_place() {
        let object = PyBytes_FromStringAndSize(ptr::null(), 9);
        assert!(!object.is_null(), "{:?}", take_error());
        let data = PyBytes_AsString(object);
        // `PyBytes_AS_STRING` is an inline macro over `ob_sval` at offset 32.
        assert_eq!(data as usize, object as usize + 32);
        // SAFETY: nine content bytes and the NUL belong to the new object.
        unsafe {
            ptr::copy_nonoverlapping(c"123456789".as_ptr(), data, 9);
            assert_eq!(*data.add(9), 0);
        }
        assert_eq!(bytes_data(object).unwrap(), b"123456789");
        let copy = bytes(b"123456789");
        assert_eq!(PyObject_Hash(object), PyObject_Hash(copy));
        dec_ref(copy);
        assert_eq!(content(object), b"123456789");
        assert!(PyBytes_FromStringAndSize(ptr::null(), isize::MAX).is_null());
        assert_eq!(
            take_error().as_deref(),
            Some("MemoryError: cannot allocate bytes")
        );
    }

    #[test]
    fn bytearray_from_an_integer_is_zeroed() {
        let three = PyLong_FromLong(3);
        assert_eq!(content(PyByteArray_FromObject(three)), [0, 0, 0]);
        dec_ref(three);
        let negative = PyLong_FromLong(-1);
        assert_eq!(
            error(PyByteArray_FromObject(negative)),
            "ValueError: negative count"
        );
        dec_ref(negative);
    }

    #[test]
    fn bytearray_concat_joins_any_buffers() {
        let left = bytes(b"ab");
        let right = PyByteArray_FromStringAndSize(c"cd".as_ptr(), 2);
        let joined = PyByteArray_Concat(left, right);
        assert!(matches!(kind_ref(joined), Some(ShimKind::ByteArray { .. })));
        assert_eq!(content(joined), b"abcd");
        dec_ref(left);
        dec_ref(right);
    }

    #[test]
    fn contiguous_views_are_copied_only_when_needed() {
        let source = bytes(b"abcd");
        assert_eq!(
            content(PyMemoryView_GetContiguous(
                source,
                PYBUF_READ,
                b'C' as c_char
            )),
            b"abcd"
        );
        assert_eq!(
            error(PyMemoryView_GetContiguous(
                source,
                PYBUF_WRITE,
                b'C' as c_char
            )),
            "BufferError: underlying buffer is not writable"
        );
        assert_eq!(
            error(PyMemoryView_GetContiguous(source, 0, b'C' as c_char)),
            "SystemError: bad argument to internal function"
        );
        dec_ref(source);

        // Two rows of three, stored column by column.
        let data = *b"adbecf";
        let (mut shape, mut strides) = ([2, 3], [1, 2]);
        let columns = strided(&data, &mut shape, &mut strides);
        assert_eq!(
            content(PyMemoryView_GetContiguous(
                columns,
                PYBUF_READ,
                b'C' as c_char
            )),
            b"abcdef"
        );
        dec_ref(columns);

        // Every second byte.
        let (mut shape, mut strides) = ([3], [2]);
        let sparse = strided(&data, &mut shape, &mut strides);
        assert_eq!(content(PyBytes_FromObject(sparse)), b"abc");
        dec_ref(sparse);
    }
}
