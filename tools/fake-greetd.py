#!/usr/bin/env python3
"""Un faux greetd pour tester `dot greeter` : écoute sur le socket donné, accepte le mot de passe « dot »,
et écrit chaque requête reçue (sans le mot de passe) sur la sortie.
    tools/fake-greetd.py /tmp/x/greetd.sock &
    GREETD_SOCK=/tmp/x/greetd.sock CAGE_ID=greeter tools/cage-test.sh start greeter
"""
import json, os, socket, struct, sys

path = sys.argv[1]
if os.path.exists(path):
    os.unlink(path)
srv = socket.socket(socket.AF_UNIX)
srv.bind(path)
srv.listen()


def recv(c):
    head = c.recv(4, socket.MSG_WAITALL)
    if len(head) < 4:
        return None
    (n,) = struct.unpack("=I", head)
    return json.loads(c.recv(n, socket.MSG_WAITALL))


def send(c, msg):
    b = json.dumps(msg).encode()
    c.sendall(struct.pack("=I", len(b)) + b)


while True:
    c, _ = srv.accept()
    with c:
        while (req := recv(c)) is not None:
            kind = req["type"]
            shown = {**req, "response": "***"} if "response" in req else req
            print(json.dumps(shown), flush=True)
            if kind == "create_session":
                send(c, {"type": "auth_message", "auth_message_type": "secret", "auth_message": "Password: "})
            elif kind == "post_auth_message_response":
                ok = req.get("response") == "dot"
                send(c, {"type": "success"} if ok else {"type": "error", "error_type": "auth_error", "description": "pam"})
            else:  # start_session, cancel_session
                send(c, {"type": "success"})
