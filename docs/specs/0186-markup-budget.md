# Markup execution budget

Markup execution uses a bounded per-thread CPU-time budget so scheduler pauses and system sleep do not count as view computation. The host may configure the limit; the framework reports an overrun with source context and keeps the last valid UI generation active.

A transient execution failure may be retried after a subsequent change. A source error remains visible until a successful reload. Recovery must not expose a partially built generation.

The behaviour VM's 50 ms allowance is thread CPU time too (B0463), sampled every 64th interrupt like the markup VM, with a 1 s wall-clock backstop for hangs; both report the same "exceeded 50 ms" error.
