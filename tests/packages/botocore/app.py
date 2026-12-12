import os

os.environ.update(
    AWS_ACCESS_KEY_ID="test",
    AWS_SECRET_ACCESS_KEY="test",
    AWS_DEFAULT_REGION="us-east-1",
    AWS_EC2_METADATA_DISABLED="true",
    AWS_CONFIG_FILE="/dev/null",
    AWS_SHARED_CREDENTIALS_FILE="/dev/null",
)

import botocore.session
from botocore.stub import Stubber

session = botocore.session.get_session()
client = session.create_client("s3", region_name="us-east-1")

stubber = Stubber(client)
stubber.add_response(
    "list_buckets",
    {"Buckets": [{"Name": "alpha"}, {"Name": "beta"}]},
    {},
)
with stubber:
    result = client.list_buckets()
print("buckets", [bucket["Name"] for bucket in result["Buckets"]])
print("service", client.meta.service_model.service_name)
print("region", client.meta.region_name)

errors = Stubber(client)
errors.add_client_error("head_bucket", "404", "NoSuchBucket")
with errors:
    try:
        client.head_bucket(Bucket="missing")
    except client.exceptions.ClientError as exc:
        print("error", exc.response["Error"]["Code"])
print("version", botocore.__version__)
