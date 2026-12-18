//! `BaseException` method bodies (CPython `Objects/exceptions.c`).
//!
//! [`crate::exc::exception_attr`] exposes these names as bound-method values,
//! and [`crate::exc::exception_method_call`] dispatches calls to them. The
//! payload itself lives in [`crate::exc::ExcData`]; this module only reads it
//! and, where the runtime stores one, updates the receiver's attribute table.
//!
//! The three CPython methods that mutate the exception are approximated the
//! way the payload allows:
//!
//! * `__setstate__` restores the receiver's instance attributes from a dict
//!   (the pickle state), routing exception members such as `args` through the
//!   native setter while ordinary attributes go to the instance table. Built-in
//!   exceptions have no attribute table to attach ordinary attributes to. The
//!   legacy tuple form (`self.args = state`) replaces the stored arguments.
//! * `__reduce__`/`__reduce_ex__` return the reconstruction tuple
//!   `(type(self), self.args[, instance_dict])`, which is what `copy`,
//!   `copyreg` and `pickle` consume.
//! * `with_traceback` validates its argument and stores an explicitly assigned
//!   traceback chain (`None` clears it); a later raise prepends its own frame.

use super::{exception_arity, ExcData, NONE, TYPE_ERROR};
use crate::value;

/// `BaseException.__setstate__(state)`.
///
/// A dict state restores the receiver's attributes; the pairs are snapshotted
/// before any attribute write so a key whose `__hash__`/`__eq__` mutates the
/// dict cannot invalidate the iteration (the CPython gh-97591 fix). A tuple
/// state is the legacy `self.args = state` form; it replaces the stored
/// arguments through the exception setter.
///
/// Any other state reports `TypeError: state is not a dictionary`.
pub(super) fn setstate(object: i64, _data: &ExcData, args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exception_arity("__setstate__", 1, args.len());
    }
    let state = args[0];
    let Some(pairs) = value::as_dict(state) else {
        if value::as_tuple(state).is_some() {
            // Legacy pickle form: `self.args = state`.
            return super::exception_setattr(object, "args", state).unwrap_or(NONE);
        }
        return super::raise_with_message(TYPE_ERROR, "state is not a dictionary");
    };
    // Take strong references (tagged values) before running any user code:
    // restoring an attribute can call back into Python and mutate the dict.
    let snapshot: Vec<(i64, i64)> = pairs.to_vec();
    for (key, new_value) in snapshot {
        let Some(name) = value::as_str(key) else {
            return super::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "attribute name must be string, not '{}'",
                    value::type_name(key)
                ),
            );
        };
        if let Some(result) = super::exception_setattr(object, name, new_value) {
            if super::pending() {
                return result;
            }
            continue;
        }
        let name = name.to_string();
        value::instance_setattr(object, name, new_value);
    }
    NONE
}

/// `BaseException.__reduce__()`: `(type(self), self.args[, self.__dict__])`.
///
/// The third item is only present when the receiver has instance attributes,
/// matching CPython (an exception with an empty `__dict__` reduces to the
/// two-item form).
pub(super) fn reduce(object: i64, data: &ExcData) -> i64 {
    let args = super::args_tuple(data);
    let class = value::type_class(object);
    let roots = crate::heap::root_values(&[args, class]);
    let mut items = vec![class, args];
    if let Some(dictionary) = value::instance_dict(object) {
        let empty = value::as_dict(dictionary).is_none_or(|pairs| pairs.is_empty());
        if !empty {
            crate::heap::root_values(&[dictionary]);
            items.push(dictionary);
        }
    }
    let result = value::tuple_new(items);
    crate::heap::release_roots(roots);
    result
}

/// `BaseException.__reduce_ex__(protocol)`.
///
/// The protocol selects the pickle representation; Hydro has one
/// representation, so the argument only has to be present.
pub(super) fn reduce_ex(object: i64, data: &ExcData, args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exception_arity("__reduce_ex__", 1, args.len());
    }
    reduce(object, data)
}

/// `BaseException.__init__(*args)`.
///
/// CPython stores the positional arguments as `self.args` and derives `str`
/// from them; `OSError` and its subclasses additionally parse
/// `(errno, strerror[, filename[, winerror[, filename2]]])` into their member
/// descriptors. A user subclass reaches this through
/// `super().__init__(message)`, which is why the arguments must replace (not
/// keep) the ones the allocator saw.
pub(super) fn init(object: i64, args: &[i64]) -> i64 {
    let Some(data) = value::exception_data(object) else {
        return NONE;
    };
    let tag = data.tag;
    // Groups validate their `(message, exceptions)` pair in the constructor;
    // `BaseExceptionGroup.__init__` must not reset the derived fields.
    if super::is_group_tag(tag) {
        return NONE;
    }
    let os_error = super::is_os_error_tag(tag);
    let os_fields = if os_error {
        super::parse_os_error_fields(tag, args)
    } else {
        None
    };
    let mut rendered = Vec::with_capacity(args.len());
    let mut reprs = Vec::with_capacity(args.len());
    for &item in args {
        rendered.push(value::to_string(item));
        reprs.push(value::repr(item));
    }
    let message = match &os_fields {
        Some(fields) => fields.message.clone(),
        None => super::message_from_args(tag, &rendered, &reprs),
    };
    let Some(data) = super::exception_data_mut(object) else {
        return NONE;
    };
    // CPython's `oserror_init` replaces every member descriptor; with fewer
    // than two arguments (`OSError("boom")`) they all become `None`.
    if os_error {
        data.keywords.retain(|(keyword, _)| {
            !matches!(
                keyword.as_str(),
                "errno" | "strerror" | "filename" | "filename2" | "characters_written"
            )
        });
    }
    match os_fields {
        Some(fields) => {
            data.args = fields
                .args
                .iter()
                .map(|&item| value::to_string(item))
                .collect();
            data.arg_reprs = fields
                .args
                .iter()
                .map(|&item| value::repr(item))
                .collect::<Vec<_>>()
                .into();
            data.arg_values = super::ArgValues::from(fields.args);
            for (name, item) in fields.keywords {
                super::set_exception_keyword(data, &name, item);
            }
        }
        None => {
            data.args = rendered;
            data.arg_reprs = reprs.into();
            data.arg_values = super::ArgValues::from_slice(args);
        }
    }
    data.msg = message;
    NONE
}

/// `BaseException.with_traceback(tb)`: sets `__traceback__` and returns the
/// receiver.
///
/// CPython accepts a traceback or `None` (which clears the chain); anything
/// else is a `TypeError`. A later `raise` prepends its own frame to the chain,
/// so the assigned object remains the `tb_next` of the new head.
pub(super) fn with_traceback(object: i64, args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exception_arity("with_traceback", 1, args.len());
    }
    let traceback = args[0];
    if traceback != NONE && !super::is_traceback(traceback) {
        return super::raise_with_message(
            TYPE_ERROR,
            "with_traceback() argument must be a traceback or None",
        );
    }
    super::set_exception_traceback(object, traceback);
    object
}
