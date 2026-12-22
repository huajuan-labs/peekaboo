# Benchmarks

Reproducible scripts for measuring what matters: RSS, peak memory, cold start.

Run after each milestone. Publish results as a table in the README — honest numbers beat marketing copy.

## macOS

```bash
/usr/bin/time -l cargo run --release -- info tests/sample.jpg
```

## Linux

```bash
/usr/bin/time -v cargo run --release -- info tests/sample.jpg
```

## Windows (PowerShell)

```powershell
# Use Get-Process peekaboo | Select WorkingSet64 after launch
```

## Targets

| Metric | Target |
| --- | --- |
| Idle RSS | 15–30 MB |
| Cold start to first frame | < 200 ms |
| Peak RSS, 50 MP JPEG | < 150 MB |
| 100k thumbnail scroll | < 80 MB |
