from google.auth.credentials import AnonymousCredentials
from google.auth.transport.requests import Request

credentials = AnonymousCredentials()
print("valid", credentials.valid)
print("token", credentials.token)
print("quota_project", credentials.quota_project_id)

request = Request()
print("request", request.__class__.__name__)
print("callable", callable(request))
