# Replay a thread-order bug with rewindvm

`cargo nextest run -E 'binary(worker_repeat)'` compares one worker with four, 64 times for each expression. When it
fails, [rewindvm](https://rewindvm.dev) can record a failing run that replays exactly.

1. Run the `rewind` workflow with the expression that failed, or `rewind/run.sh FILE.nix` on x86_64 Linux with KVM
   and Nix. It stops at the first thread schedule that differs and names the step that decides it.
2. If no schedule differs, try `points`. That build can also switch threads inside the scheduler, but is slower.
3. Download `rewind-results`, then replay on a machine with the same CPU make (AMD or Intel):

   ```console
   $ rewind import failing.rwd
   $ rewind replay @
   $ rewind gdb @ STEP
   ```

rewindvm has one virtual CPU, so a bug that needs two threads running at the same instant may never show there.
