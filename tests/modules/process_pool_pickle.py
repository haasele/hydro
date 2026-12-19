"""Pickling stdlib-module classes and ProcessPoolExecutor round trips.

Exercises the globals() view creation/reconciliation path: classes and
constants defined in stdlib modules must stay visible while a
ProcessPoolExecutor is active, and ForkingPickler must resolve such classes
by reference (concurrent.futures.process._CallItem).
"""
import concurrent.futures as cf
from concurrent.futures import _base
import concurrent.futures.process as process_module
import io
import multiprocessing.reduction
import operator
import pickle


def _triple(value):
    return value * 3


def _square(value):
    return value * value


def _main():
    print("module_attrs", hasattr(process_module, "_CallItem"), hasattr(_base, "RUNNING"))
    print("running_const", _base.RUNNING)

    call_item = process_module._CallItem(7, operator.mul, (6, 7), {})
    buf = io.BytesIO()
    multiprocessing.reduction.ForkingPickler(buf, 4).dump(call_item)
    loaded = pickle.loads(buf.getvalue())
    print(
        "instance",
        type(loaded).__module__,
        type(loaded).__name__,
        loaded.work_id,
        loaded.fn(*loaded.args, **loaded.kwargs),
        loaded.args,
        sorted(loaded.kwargs.items()),
    )

    buf = io.BytesIO()
    multiprocessing.reduction.ForkingPickler(buf, 4).dump(process_module._CallItem)
    cls = pickle.loads(buf.getvalue())
    print("class", cls.__module__, cls.__name__, cls is process_module._CallItem)

    future = cf.Future()
    print("future_new", future.running(), future.done(), future.cancelled())
    print("future_run", future.set_running_or_notify_cancel(), future.running(), future.done())
    future.set_result(5)
    print("future_result", future.result(), future.done())
    cancelled = cf.Future()
    print("future_cancel", cancelled.cancel(), cancelled.cancelled(), cancelled.running(), cancelled.done())

    with cf.ProcessPoolExecutor(2) as executor:
        print("pool_map", list(executor.map(_triple, range(-2, 3))))
        submitted = executor.submit(_square, 7)
        print("pool_submit", submitted.result())


if __name__ == "__main__":
    _main()
