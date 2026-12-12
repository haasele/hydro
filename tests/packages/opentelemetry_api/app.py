from opentelemetry import context, trace
from opentelemetry.trace import SpanKind, Status, StatusCode

tracer = trace.get_tracer("demo", "1.0.0")
with tracer.start_as_current_span("outer", kind=SpanKind.SERVER) as span:
    span.set_attribute("http.method", "GET")
    span.add_event("started", {"attempt": 1})
    with tracer.start_as_current_span("inner") as child:
        child.set_status(Status(StatusCode.OK))
        print("child_recording", child.is_recording())
    print("outer_valid", span.get_span_context().is_valid)
    print("recording", span.is_recording())

print("current_valid", trace.get_current_span().get_span_context().is_valid)
token = context.attach(context.Context())
context.detach(token)
print("context_roundtrip", context.get_current() is not None)
print("api_version", trace.__name__)
