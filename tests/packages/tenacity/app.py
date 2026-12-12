from tenacity import (
    retry,
    retry_if_exception_type,
    stop_after_attempt,
    stop_after_delay,
    wait_fixed,
    before_log,
    after_log,
    RetryError,
)

attempts = {"value": 0}


@retry(stop=stop_after_attempt(3), wait=wait_fixed(0), reraise=True)
def flaky_success():
    attempts["value"] += 1
    if attempts["value"] < 3:
        raise ValueError(f"attempt {attempts['value']}")
    return "ok"


print("success", flaky_success(), "attempts", attempts["value"])

calls = {"n": 0}


@retry(stop=stop_after_attempt(2), wait=wait_fixed(0),
       retry=retry_if_exception_type(KeyError))
def always_fail():
    calls["n"] += 1
    raise KeyError("missing")


try:
    always_fail()
except RetryError as exc:
    print("retry_error", calls["n"], type(exc.last_attempt.exception()).__name__)

order = []


@retry(stop=stop_after_attempt(2), wait=wait_fixed(0),
       retry=retry_if_exception_type(RuntimeError))
def logged(flag):
    order.append(flag)
    if len(order) < 2:
        raise RuntimeError("retry me")
    return flag


print("logged", logged(1), order)
print("stats", sorted(flaky_success.retry.statistics))
