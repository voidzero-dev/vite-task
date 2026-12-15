# output_forwarding_failure_fast_fails_run

A task that fails because its output can't be forwarded fast-fails the run like any other failure. `vtt broken-stdout` gives `vt` a stdout whose writes all fail, so `noisy` fails when it prints. `noisy` and `hangs-beside-noisy` share a 2-way barrier, so the hanging task is running when `noisy` fails. Completing without a timeout shows the run killed it. The output can't be seen.

## `vtt broken-stdout -- vt run forward-failure`

noisy fails to forward its output, so hangs-beside-noisy is killed

**Exit code:** 1

```
```
