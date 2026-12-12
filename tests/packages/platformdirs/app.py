import os

os.environ["HOME"] = "/home/demo"
os.environ["XDG_DATA_HOME"] = "/home/demo/.local/share"
os.environ["XDG_CACHE_HOME"] = "/home/demo/.cache"
os.environ["XDG_CONFIG_HOME"] = "/home/demo/.config"
os.environ["XDG_STATE_HOME"] = "/home/demo/.local/state"

import platformdirs


def show(label, value):
    print(label, str(value).replace("/home/demo", "~"))


show("user_data", platformdirs.user_data_dir("Hydro", "Example"))
show("user_cache", platformdirs.user_cache_dir("Hydro", "Example"))
show("user_config", platformdirs.user_config_dir("Hydro", "Example"))
show("user_state", platformdirs.user_state_dir("Hydro", "Example"))
show("user_log", platformdirs.user_log_dir("Hydro", "Example"))
show("site_data", platformdirs.site_data_dir("Hydro", "Example"))
show("user_documents", platformdirs.user_documents_dir())
show("user_downloads", platformdirs.user_downloads_dir())
show("user_runtime", platformdirs.user_runtime_dir("Hydro", "Example"))
dirs = platformdirs.PlatformDirs("Hydro", "Example")
show("object_data", dirs.user_data_dir)
show("object_cache", dirs.user_cache_dir)
show("object_log", dirs.user_log_dir)
