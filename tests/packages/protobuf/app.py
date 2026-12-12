from google.protobuf import descriptor_pb2, struct_pb2, timestamp_pb2, wrappers_pb2

timestamp = timestamp_pb2.Timestamp(seconds=1_700_000_000, nanos=5)
print("json", timestamp.ToJsonString())
payload = timestamp.SerializeToString()
print("bytes", payload.hex())
roundtrip = timestamp_pb2.Timestamp.FromString(payload)
print("roundtrip", roundtrip.seconds, roundtrip.nanos)

value = wrappers_pb2.Int32Value(value=7)
print("wrapper", value.value, value.SerializeToString().hex())

struct = struct_pb2.Struct()
struct.update({"a": 1, "b": [True, None, "x"]})
print("struct", struct["a"], list(struct["b"])[2])

field = descriptor_pb2.FieldDescriptorProto(name="id", number=1)
field.type = descriptor_pb2.FieldDescriptorProto.TYPE_INT64
print("field", field.name, field.type)
