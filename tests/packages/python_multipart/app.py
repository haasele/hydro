import io

from python_multipart import parse_form

boundary = b"X-BOUNDARY"
body = (
    b"--X-BOUNDARY\r\n"
    b'Content-Disposition: form-data; name="title"\r\n\r\n'
    b"report\r\n"
    b"--X-BOUNDARY\r\n"
    b'Content-Disposition: form-data; name="upload"; filename="a.txt"\r\n'
    b"Content-Type: text/plain\r\n\r\n"
    b"file-body\r\n"
    b"--X-BOUNDARY--\r\n"
)
headers = {"Content-Type": b"multipart/form-data; boundary=X-BOUNDARY"}

fields = {}
uploads = {}


def on_field(field):
    fields[field.field_name.decode()] = field.value.decode()


def on_file(file):
    uploads[file.field_name.decode()] = (file.file_name.decode(), file.file_object.read().decode())


parse_form(headers, io.BytesIO(body), on_field, on_file)
print("fields", fields)
print("files", uploads)
print("boundary", boundary)
