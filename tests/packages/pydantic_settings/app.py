import os

os.environ["DEMO_HOST"] = "example.org"
os.environ["DEMO_PORT"] = "8080"
os.environ["DEMO_DEBUG"] = "true"
os.environ["DEMO_TAGS"] = '["a", "b"]'

from pydantic_settings import BaseSettings, SettingsConfigDict


class Settings(BaseSettings):
    model_config = SettingsConfigDict(env_prefix="DEMO_")

    host: str = "localhost"
    port: int = 80
    debug: bool = False
    tags: list[str] = []


settings = Settings()
print("host", settings.host)
print("port", settings.port)
print("debug", settings.debug)
print("tags", settings.tags)
print("dump", settings.model_dump())
