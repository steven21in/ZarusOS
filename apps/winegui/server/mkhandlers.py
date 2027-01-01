#!/usr/bin/env python3
"""Make the request handler table for the server files we build in.
mkhandlers.py server_protocol.h out.c file.c..."""
import re, sys
proto, out, files = sys.argv[1], sys.argv[2], sys.argv[3:]
body = open(proto).read()
enum = body[body.index("enum request\n{"):]
enum = enum[:enum.index("REQ_NB_REQUESTS")]
names = re.findall(r"REQ_(\w+),", enum)
have = set()
for f in files:
    have.update(re.findall(r"^DECL_HANDLER\((\w+)\)", open(f).read(), re.M))
with open(out, "w") as o:
    o.write("/* Made by mkhandlers.py: the requests our window server answers. */\n")
    o.write('#include <stddef.h>\n#include "wine/server_protocol.h"\n')
    o.write("typedef void (*req_handler)( const void *req, void *reply );\n")
    for n in sorted(have):
        o.write(f"extern void req_{n}( const void *req, void *reply );\n")
    o.write("const req_handler lz_req_handlers[REQ_NB_REQUESTS] =\n{\n")
    for n in names:
        if n in have:
            o.write(f"    [REQ_{n}] = req_{n},\n")
    o.write("};\n")
print(f"{len(have)} of {len(names)} requests answered")
