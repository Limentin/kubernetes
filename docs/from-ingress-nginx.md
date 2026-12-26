# Coming from Ingress NGINX

The Kubernetes project retired Ingress NGINX in March 2026: no fixes since then, not even for security holes. This page shows where each of its settings went. Limentin has the Gateway API and no `Ingress` objects, so the objects have to be written anew. The good news is that both can run side by side until the last host has moved.

## The way

1. **Install** Limentin next to Ingress NGINX. It gets an address of its own, so nothing changes yet.
2. **Translate.** [`ingress2gateway`](https://github.com/kubernetes-sigs/ingress2gateway) of the Kubernetes project reads the `Ingress` objects of a cluster with `--providers=ingress-nginx` and writes a `Gateway` and `HTTPRoute` objects. Set `gatewayClassName: limentin` in the result. It warns about what it can't translate: that is what the tables below are for.
3. **Read the section about differences.** A translation that looks right can behave differently.
4. **Try it** against the new address: `curl --resolve shop.example.com:443:<address> https://shop.example.com/`.
5. **Move one host at a time** in DNS. Lower its time to live a day before, so that you can go back quickly.
6. Remove Ingress NGINX when its log stays empty.

## What behaves differently

| Ingress NGINX | Limentin |
|---|---|
| A regular expression matches from the start of the path, and **ignores upper and lower case** | It has to match the **whole** path, exactly as written. `/[A-Z]{3}` becomes `/(?i:[A-Z]{3}).*` to stay the same |
| `use-regex` or `rewrite-target` on one Ingress makes **every path of that host** a regular expression, also those of other Ingress objects | Each match says by itself what it is |
| A prefix `/shop/` also redirects `/shop` to `/shop/` | No redirect by itself. Add a rule with `RequestRedirect` if somebody relies on it |
| `..` and `//` in a path are resolved first | The request gets 400 |
| `use-regex` was needed for `/a.*`-like paths of type `ImplementationSpecific` | Only `Exact`, `PathPrefix` and `RegularExpression` |
| Request bodies over 1 MB get 413 | No limit, unless a `RoutePolicy` has `maxRequestBytes` |
| Backends get 60 s between two reads | No limit for the whole answer. `timeouts.request` in the route sets one, and `idleSeconds` in a `RoutePolicy` limits the silence |
| A failed request is tried at another pod, for errors and timeouts | Only when the pod couldn't be reached. `retry` in the route asks for more |

## Annotations

All of them begin with `nginx.ingress.kubernetes.io/`.

| Annotation | Now |
|---|---|
| `rewrite-target` | Filter `URLRewrite` with `ReplacePrefixMatch` or `ReplaceFullPath`. **Groups such as `$2` have no counterpart** in the Gateway API |
| `app-root` | A rule for the exact path `/` with `RequestRedirect` |
| `ssl-redirect`, `force-ssl-redirect` | A route on the HTTP listener with `RequestRedirect` and `scheme: https` |
| `permanent-redirect`, `temporal-redirect` | `RequestRedirect` with `statusCode` |
| `canary-weight` | `weight` of each backend |
| `canary-by-header` | A match with the header in the same route |
| `enable-cors`, `cors-*` | Filter `CORS` |
| `backend-protocol: GRPC` | A `GRPCRoute` |
| `backend-protocol: HTTPS`, `proxy-ssl-*` | `BackendTLSPolicy`. It always checks the certificate |
| `proxy-ssl-secret` | `spec.tls.backend` of the `Gateway` |
| `auth-tls-secret`, `auth-tls-verify-client` | `spec.tls.frontend` of the `Gateway`, for a whole port |
| `ssl-passthrough` | A listener with `tls.mode: Passthrough` and a `TLSRoute` |
| `proxy-read-timeout`, `proxy-send-timeout` | `timeouts` in the route, `idleSeconds` in a `RoutePolicy` |
| `proxy-next-upstream*` | `retry` in the route |
| `upstream-vhost` | `URLRewrite` with `hostname` |
| `custom-headers` | `ResponseHeaderModifier` |
| `mirror-target` | Filter `RequestMirror` |
| `limit-rps`, `limit-connections` | `limits` in a `RoutePolicy`, with `requests` or `concurrent` |
| `proxy-body-size` | `maxRequestBytes` in a `RoutePolicy` |
| `affinity: cookie`, `session-cookie-*` | `sticky` in a `BackendPolicy` |
| `load-balance` | `balance` in a `BackendPolicy` |
| `service-upstream` | None needed: the gateway sends to the pods, and drains those that stop |

## What isn't there yet

| Annotation | What to do |
|---|---|
| `auth-url`, `auth-signin`, `auth-type`, `auth-secret` | The gateway itself can check passwords and tokens, but there is no object for it yet. Until then the service has to do it |
| `allow-source-range`, `denylist-source-range` | The same. A `NetworkPolicy` or `loadBalancerSourceRanges` helps meanwhile |
| `configuration-snippet`, `server-snippet`, `stream-snippet` | **They won't come.** Text that goes into a config unchecked was the reason for the worst holes of Ingress NGINX |
| `enable-modsecurity` | A web application firewall is step 13 of the plan |
| `tcp-services` and `udp-services` in the ConfigMap | They are there, as `TCPRoute` and `UDPRoute` |

## The same example twice

```yaml
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: shop
  annotations:
    nginx.ingress.kubernetes.io/limit-rps: "20"
    nginx.ingress.kubernetes.io/affinity: cookie
    nginx.ingress.kubernetes.io/proxy-body-size: 8m
spec:
  ingressClassName: nginx
  tls: [{ hosts: [shop.example.com], secretName: shop-certificate }]
  rules:
    - host: shop.example.com
      http:
        paths:
          - { path: /, pathType: Prefix, backend: { service: { name: shop, port: { number: 80 } } } }
```

The file [`examples/shop.yaml`](../examples/shop.yaml) has the same for Limentin. It is longer, and it says what the annotations and Ingress NGINX did silently, such as the redirect to HTTPS.
