from concurrent import futures

import grpc


def echo(request, context):
    return b"echo:" + request


class Handler(grpc.GenericRpcHandler):
    def service(self, handler_call_details):
        return grpc.unary_unary_rpc_method_handler(echo)


server = grpc.server(futures.ThreadPoolExecutor(max_workers=1))
server.add_generic_rpc_handlers((Handler(),))
port = server.add_insecure_port("127.0.0.1:0")
server.start()
with grpc.insecure_channel(f"127.0.0.1:{port}") as channel:
    call = channel.unary_unary("/demo.Echo/Call")
    print("reply", call(b"hello"))
server.stop(0)
print("version", grpc.__version__)
