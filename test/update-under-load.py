#!/usr/bin/env python3
"""Replaces the pods of a service, the gateway and the controller while requests run, and counts
the requests that fail. Every one is a mistake.

Needs the cluster of `cluster.sh` and its KUBECONFIG. Takes about a minute and a half. The only
argument is where the port 30473 of the node can be reached, 127.0.0.1:18473 without one.
"""

import asyncio
import collections
import pathlib
import subprocess
import sys
import time

HERE = pathlib.Path(__file__).parent
NAMESPACE = "limentin-load"
CLIENTS = 40
# A client that opens a new connection now and then meets every copy of the gateway.
REQUESTS_PER_CONNECTION = 200


def kubectl(*arguments):
  done = subprocess.run(["kubectl", *arguments], capture_output=True, text=True, check=False)
  if done.returncode != 0:
    sys.exit(f"kubectl {' '.join(arguments)}: {done.stderr}")
  return done.stdout.strip()


class Load:
  def __init__(self, host, port):
    self.host = host
    self.port = port
    self.good = 0
    self.bad = collections.Counter()
    self.slowest = 0.0
    self.runs = True

  async def request(self, reader, writer):
    writer.write(f"GET /hello HTTP/1.1\r\nhost: {self.host}\r\n\r\n".encode())
    head = await reader.readuntil(b"\r\n\r\n")
    status = head.split(b" ", 2)[1].decode()
    lower = head.lower()
    length = int(lower.split(b"content-length:", 1)[1].split(b"\r\n", 1)[0])
    await reader.readexactly(length)
    return status, b"connection: close" in lower

  async def client(self):
    while self.runs:
      writer = None
      what = "connect"
      try:
        reader, writer = await asyncio.wait_for(asyncio.open_connection(self.host, self.port), 5)
        for number in range(REQUESTS_PER_CONNECTION):
          if not self.runs:
            break
          what = "first request" if number == 0 else "later request"
          start = time.monotonic()
          status, is_last = await asyncio.wait_for(self.request(reader, writer), 10)
          self.slowest = max(self.slowest, time.monotonic() - start)
          if status == "200":
            self.good += 1
          else:
            self.bad[f"status {status}"] += 1
          if is_last:
            break
          await asyncio.sleep(0.01)
      except (OSError, asyncio.IncompleteReadError, asyncio.TimeoutError) as error:
        self.bad[f"{what}: {type(error).__name__}"] += 1
        await asyncio.sleep(0.05)
      finally:
        if writer:
          writer.close()


async def during(load, name, work):
  good, bad, load.slowest = load.good, load.bad.copy(), 0.0
  start = time.monotonic()
  await asyncio.to_thread(work)
  await asyncio.sleep(2)
  failed = load.bad - bad
  print(f"{name}: {load.good - good} requests in {time.monotonic() - start:.0f} s, "
        f"{sum(failed.values())} failed {dict(failed) or ''}, "
        f"slowest {load.slowest * 1000:.0f} ms", flush=True)


def replace(deployment, namespace=NAMESPACE):
  kubectl("rollout", "restart", f"deployment/{deployment}", "-n", namespace)
  kubectl("rollout", "status", f"deployment/{deployment}", "-n", namespace, "--timeout=120s")
  # The old pods are still stopping when the new ones are ready.
  time.sleep(12)


def change_the_route():
  for number in range(30):
    patch = '[{"op":"replace","path":"/spec/rules/0/matches",' \
            f'"value":[{{"path":{{"value":"/"}}}},{{"path":{{"value":"/{number}"}}}}]}}]'
    kubectl("patch", "httproute", "load", "-n", NAMESPACE, "--type=json", "-p", patch)


async def main():
  kubectl("apply", "-f", str(HERE / "update-under-load.yaml"))
  # Without anything that gives it an address, the gateway never counts as programmed.
  accepted = "--for=condition=Accepted"
  kubectl("wait", "gateway/load", "-n", NAMESPACE, accepted, "--timeout=60s")
  for deployment in ("echo", "load-limentin"):
    kubectl("rollout", "status", f"deployment/{deployment}", "-n", NAMESPACE, "--timeout=120s")
  host, port = (sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1:18473").split(":")
  load = Load(host, int(port))
  clients = [asyncio.create_task(load.client()) for _ in range(CLIENTS)]
  controller = kubectl("get", "deployments", "-A", "-l", "app.kubernetes.io/component=controller",
                       "-o", "jsonpath={.items[0].metadata.namespace} {.items[0].metadata.name}")
  namespace, name = controller.split()
  await during(load, "nothing changes", lambda: time.sleep(3))
  await during(load, "the route changes 30 times", change_the_route)
  await during(load, "new pods for the service", lambda: replace("echo"))
  await during(load, "new pods for the gateway", lambda: replace("load-limentin"))
  await during(load, "new pods for the controller", lambda: replace(name, namespace))
  load.runs = False
  await asyncio.gather(*clients)
  kubectl("delete", "namespace", NAMESPACE, "--wait=false")
  if load.bad:
    sys.exit(f"{sum(load.bad.values())} requests failed")
  print(f"{load.good} requests, and none failed")


asyncio.run(main())
