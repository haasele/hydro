from annotated_doc import Doc


def greet(name: Doc("The person to greet."), count: Doc("How many times.") = 1) -> str:
    return " ".join([f"hello {name}"] * count)


print(greet("hydro", 2))
annotations = greet.__annotations__
print("name_doc", annotations["name"])
print("count_doc", annotations["count"])
print("str", str(annotations["name"]))


class Greeter:
    def run(self, who: Doc("Target of the greeting.")) -> None:
        print("run", who)


print("method_doc", Greeter.run.__annotations__["who"])
