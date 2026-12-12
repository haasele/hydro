from google.protobuf import duration_pb2
from google.rpc import code_pb2, error_details_pb2, status_pb2

status = status_pb2.Status(code=code_pb2.NOT_FOUND, message="missing resource")
print("status", status.code, status.message)
payload = status.SerializeToString()
print("bytes", payload.hex())
roundtrip = status_pb2.Status.FromString(payload)
print("roundtrip", roundtrip.code, roundtrip.message)

detail = error_details_pb2.RetryInfo()
detail.retry_delay.FromSeconds(5)
print("retry", detail.retry_delay.seconds)

duration = duration_pb2.Duration(seconds=90, nanos=500)
print("duration", duration.ToJsonString())
print("descriptor", status_pb2.Status.DESCRIPTOR.full_name)
