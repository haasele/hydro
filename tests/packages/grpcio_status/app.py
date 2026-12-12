import grpc
from google.rpc import code_pb2, status_pb2
from grpc_status import rpc_status

status = status_pb2.Status(code=code_pb2.INVALID_ARGUMENT, message="bad input")
error = rpc_status.to_status(status)
print("code", error.code == grpc.StatusCode.INVALID_ARGUMENT)
print("details", error.details)

from_call = rpc_status.from_call
print("from_call", callable(from_call))
print("version", grpc.__version__)
