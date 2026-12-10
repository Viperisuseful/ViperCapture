#!/usr/bin/env python3
"""Latency and throughput benchmark comparing the Python and Rust servers.

Measures sequential and concurrent render latency for identical requests
against both implementations. Both servers must be running with equivalent
configuration.

Usage: python3 tests/benchmark.py [--python-url ...] [--rust-url ...] [--requests 30] [--concurrency 8]
"""
import argparse
import asyncio
import json
import statistics
import time
import urllib.request


def render_sync(base, payload):
    body = json.dumps(payload).encode()
    req = urllib.request.Request(base + "/v1/render", data=body, headers={"content-type": "application/json"}, method="POST")
    start = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=120) as response:
            response.read()
            return time.perf_counter() - start, response.status
    except Exception:
        return time.perf_counter() - start, 0


async def render_async(client, base, payload):
    start = time.perf_counter()
    try:
        response = await client.post(base + "/v1/render", json=payload, timeout=120)
        await response.aread()
        return time.perf_counter() - start, response.status_code
    except Exception:
        return time.perf_counter() - start, 0


def percentile(values, pct):
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, round((pct / 100) * (len(ordered) - 1))))
    return ordered[index]


def summarize(name, samples, elapsed):
    latencies = sorted(v for v, status in samples if status == 200)
    failures = len(samples) - len(latencies)
    if not latencies:
        print(f"  {name}: all {len(samples)} requests failed")
        return None
    result = {
        "mean": statistics.mean(latencies),
        "p50": percentile(latencies, 50),
        "p95": percentile(latencies, 95),
        "min": min(latencies),
        "max": max(latencies),
        "throughput": len(latencies) / elapsed,
        "failures": failures,
    }
    print(f"  {name}: mean {result['mean']*1000:.0f}ms p50 {result['p50']*1000:.0f}ms p95 {result['p95']*1000:.0f}ms "
          f"min {result['min']*1000:.0f}ms max {result['max']*1000:.0f}ms throughput {result['throughput']:.1f} req/s failures {failures}")
    return result


async def run_async_batch(base, payload, count, concurrency):
    import httpx
    semaphore = asyncio.Semaphore(concurrency)
    async with httpx.AsyncClient() as client:
        async def one():
            async with semaphore:
                return await render_async(client, base, payload)
        start = time.perf_counter()
        samples = await asyncio.gather(*[one() for _ in range(count)])
        return samples, time.perf_counter() - start


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--python-url", default="http://127.0.0.1:8801")
    parser.add_argument("--rust-url", default="http://127.0.0.1:8802")
    parser.add_argument("--origin", default="http://127.0.0.1:8799")
    parser.add_argument("--requests", type=int, default=30)
    parser.add_argument("--concurrency", type=int, default=6)
    parser.add_argument("--warmup", type=int, default=3)
    args = parser.parse_args()

    payload = {"url": args.origin + "/page", "output": "png", "viewport": {"width": 640, "height": 480}, "wait_for": {"delay_ms": 50}}
    results = {}

    for name, base in [("python", args.python_url), ("rust", args.rust_url)]:
        print(f"{name}: warmup")
        for _ in range(args.warmup):
            render_sync(base, payload)

        print(f"{name}: sequential x{args.requests}")
        samples = []
        start = time.perf_counter()
        for _ in range(args.requests):
            samples.append(render_sync(base, payload))
        elapsed = time.perf_counter() - start
        results[f"{name}_sequential"] = summarize(f"{name} sequential", samples, elapsed)

        print(f"{name}: concurrent x{args.requests} at {args.concurrency}")
        samples, elapsed = asyncio.run(run_async_batch(base, payload, args.requests, args.concurrency))
        results[f"{name}_concurrent"] = summarize(f"{name} concurrent", samples, elapsed)

    print()
    output = {"payload": {"viewport": payload["viewport"], "output": "png"}, "requests": args.requests, "concurrency": args.concurrency, "results": results}
    with open("/tmp/benchmark_results.json", "w") as handle:
        json.dump(output, handle, indent=2)
    print("saved /tmp/benchmark_results.json")

    for mode in ("sequential", "concurrent"):
        py, rs = results.get(f"python_{mode}"), results.get(f"rust_{mode}")
        if py and rs:
            print(f"{mode}: rust mean is {py['mean']/rs['mean']:.2f}x python, throughput {rs['throughput']/py['throughput']:.2f}x")


if __name__ == "__main__":
    main()
