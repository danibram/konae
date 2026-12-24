"""Start the V8 worker under the strict sandbox, as the Kernel does, and send it two requests."""
import json,os,struct,subprocess,sys
src="""export async function handle(request){ const out={};
 for (const name of ['require','process','Deno','Bun','fetch']) out[name]=typeof globalThis[name];
 return Response.json(out) }"""
env={"KONAE_FUNCTIONS_V8_REALM":__import__("os").environ.get("REALM","fresh"),"KONAE_INTERNAL_FUNCTIONS_SANDBOX":"linux-v1","KONAE_INTERNAL_FUNCTIONS_UID":"10002","KONAE_INTERNAL_FUNCTIONS_GID":"10002"}
p=subprocess.Popen(["/bench/konae-functions-runner-v8","--function-worker"],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,env=env,cwd="/")
boot=bytes(eval(sys.argv[1]))
p.stdin.write(boot)
def send(m): b=json.dumps(m).encode(); p.stdin.write(struct.pack(">I",len(b))+b); p.stdin.flush()
def read():
    h=p.stdout.read(4)
    return json.loads(p.stdout.read(struct.unpack(">I",h)[0])) if len(h)==4 else None
send({"kind":"Init","abi":"konae-functions-ipc/7","bundles":{"orders":src},"generation":"g","limits":{"heap_bytes":64<<20,"response_bytes":2<<20,"rss_bytes":256<<20,"operation_limit":64}})
print(read())
status=open(f"/proc/{p.pid}/status").read()
print({l.split(":")[0]:l.split()[1:] for l in status.splitlines() if l.split(":")[0] in ("Uid","Gid","CapEff","CapBnd","NoNewPrivs","Seccomp","Threads","VmRSS")})
send({"kind":"Invoke","capability":{"generation":"g","request":1,"token":"t"},"function":"orders","input":{"url":"http://a.test/","method":"GET","headers":[],"actor":""}})
print(read()); p.stdin.close(); p.wait(5); print(p.stderr.read().decode()[-800:])
