import pickle

records = [
    {"id": i, "name": "item-%d" % (i % 17), "score": float(i) * 0.5, "tags": [i, i + 1]}
    for i in range(4000)
]
payload = pickle.dumps(records, protocol=pickle.HIGHEST_PROTOCOL)
restored = pickle.loads(payload)
print(len(restored), restored[3999]["id"], restored[3999]["tags"][1])
