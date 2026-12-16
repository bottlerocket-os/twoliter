# bootconfig

Bootconfig provides both a library and a binary to merge bootconfig drop-ins and compose kernel
command lines for Bottlerocket images. A drop-in is a file a package contributes that assigns
kernel and init parameters.

## Commands

- `merge-bootconfig` rewrites the bootconfig drop-ins before encoding, keeping the last assignment
  of each key as written, since `bootconfig -a` rejects a repeated key.
- `cmdline` produces a file combining the binary bootconfig with the image's base kernel and init
  arguments. Kernel parameters precede the base kernel arguments; init parameters follow `--`,
  before the base init arguments.

## Usage

```bash
bootconfig merge-bootconfig --input bootconfig.in --output bootconfig.merged
bootconfig cmdline --boot-path uki --bootconfig bootconfig.data \
  --kernel-args 'console=ttyS0 root=/dev/dm-0' \
  --init-args 'systemd.show_status=true' --output cmdline
```
