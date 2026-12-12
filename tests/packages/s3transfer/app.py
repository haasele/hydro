import io
import os

os.environ.update(
    AWS_ACCESS_KEY_ID="test",
    AWS_SECRET_ACCESS_KEY="test",
    AWS_DEFAULT_REGION="us-east-1",
    AWS_EC2_METADATA_DISABLED="true",
    AWS_CONFIG_FILE="/dev/null",
    AWS_SHARED_CREDENTIALS_FILE="/dev/null",
)

import boto3
from botocore.stub import ANY, Stubber
from s3transfer.manager import TransferConfig, TransferManager

client = boto3.client("s3", region_name="us-east-1")
config = TransferConfig(multipart_threshold=5 * 1024 * 1024, max_concurrency=1)
manager = TransferManager(client, config)

stubber = Stubber(client)
stubber.add_response(
    "put_object",
    {"ETag": '"deadbeef"'},
    {"Bucket": "demo", "Key": "report.txt", "Body": ANY},
)
with stubber:
    future = manager.upload(io.BytesIO(b"payload"), "demo", "report.txt")
    future.result()
print("uploaded", future.done())
print("threshold", config.multipart_threshold)
print("concurrency", config.max_concurrency)
manager.shutdown()
