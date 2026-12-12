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
from botocore.stub import Stubber

client = boto3.client("s3", region_name="us-east-1")
stubber = Stubber(client)
stubber.add_response(
    "list_buckets",
    {"Buckets": [{"Name": "demo"}, {"Name": "backup"}]},
    {},
)
with stubber:
    response = client.list_buckets()
print("buckets", [bucket["Name"] for bucket in response["Buckets"]])

describe = boto3.client("dynamodb", region_name="us-east-1")
dynamo = Stubber(describe)
dynamo.add_response(
    "describe_table",
    {"Table": {"TableName": "users", "ItemCount": 3}},
    {"TableName": "users"},
)
with dynamo:
    table = describe.describe_table(TableName="users")
print("table", table["Table"]["TableName"], table["Table"]["ItemCount"])
print("session_region", boto3.Session().region_name)
print("version", boto3.__version__)
