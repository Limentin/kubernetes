#!/usr/bin/env python3
"""Gives services of type LoadBalancer an address in a cluster made with kind.

Only for tests: a real cluster has something that does this. Runs until it is stopped, and uses
the cluster of `kubectl`. The addresses are the last ones in the network of the node, and the
machine needs a route to them, such as `ip route add 172.18.255.0/24 via 172.18.0.2`.
"""

import json
import subprocess
import sys
import time

START = sys.argv[1] if len(sys.argv) > 1 else "172.18.255."


def kubectl(*arguments, check=True):
  done = subprocess.run(["kubectl", *arguments], capture_output=True, text=True, check=False)
  if done.returncode != 0:
    if check:
      print(done.stderr.strip(), file=sys.stderr, flush=True)
    return None
  return done.stdout


def address_of(service):
  ingress = service.get("status", {}).get("loadBalancer", {}).get("ingress") or [{}]
  return ingress[0].get("ip")


def main():
  while True:
    text = kubectl("get", "services", "-A", "-o", "json")
    services = json.loads(text)["items"] if text else []
    services = [one for one in services if one["spec"].get("type") == "LoadBalancer"]
    used = {address_of(one) for one in services}
    for service in services:
      wanted = service["spec"].get("loadBalancerIP")
      has = address_of(service)
      if has and wanted in (None, has):
        continue
      if wanted:
        new = wanted if wanted.startswith(START) and wanted not in used else None
      else:
        free = (f"{START}{number}" for number in range(1, 200))
        new = next((one for one in free if one not in used), None)
      if new == has:
        continue
      used.add(new)
      status = {"loadBalancer": {"ingress": [{"ip": new}] if new else []}}
      metadata = service["metadata"]
      kubectl("patch", "service", metadata["name"], "-n", metadata["namespace"], "--type=merge",
              "--subresource=status", "-p", json.dumps({"status": status}))
      print(metadata["namespace"], metadata["name"], new, flush=True)
    time.sleep(0.3)


main()
