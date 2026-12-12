import uvicorn
from uvicorn.config import Config
from uvicorn.importer import import_from_string

config = Config(
    app="json:dumps",
    host="127.0.0.1",
    port=0,
    log_level="critical",
    lifespan="off",
)
print("host", config.host, "port", config.port)
print("loop", config.loop, "http", config.http)
print("lifespan", config.lifespan)
print("loaded", import_from_string("json:dumps").__name__)
print("module", uvicorn.__name__, callable(uvicorn.Server))
