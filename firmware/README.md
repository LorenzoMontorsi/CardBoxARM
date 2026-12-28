# Firmware

| File | Progetto | Licenza |
|------|----------|---------|
| `aavmf-code.fd` | edk2 ArmVirtQemu (UEFI ARM64), Debian `2025.02-8+deb13u1` | BSD-2-Clause-Patent |
| `aavmf-vars.fd` | edk2 ArmVirtQemu: variabili UEFI vuote | BSD-2-Clause-Patent |
| `aavmf-code-secure.fd` | edk2 ArmVirtQemu con Secure Boot, Debian `2025.02-8+deb13u1` | BSD-2-Clause-Patent |
| `aavmf-vars-secure.fd` | edk2 ArmVirtQemu: variabili con le chiavi di Secure Boot | BSD-2-Clause-Patent |

I file `aavmf-*` sono `AAVMF_CODE.no-secboot.fd`,
`AAVMF_VARS.fd`, `AAVMF_CODE.secboot.fd` e `AAVMF_VARS.ms.fd` (gli ultimi due, con Secure Boot e le
chiavi di Microsoft, per le macchine Windows) del pacchetto Debian `qemu-efi-aarch64_2025.02-8+deb13u1_all.deb` (SHA256
`a00b2411a79c8aeafd95a7c868ac3cd1aab592f1af9fff965f02d81a625276ed`, dal file `Packages` firmato),
senza il riempimento finale che li porta a 64 MiB e per il resto non modificati.
Licenze complete in `aavmf-licenses.txt`; sorgenti nel pacchetto sorgente `edk2` di Debian.

```
86493b7dc94bb917347116c600e7e94c12ee9b295aef990bed00a101237e0d69  aavmf-code.fd
8b634c1e6bd11607850b69111f6c4dbd1583dbbd1460dac72dbacbdc1a4a130a  aavmf-vars.fd
bcba13e91a424db8e24736299aa94a7b196adc3ed8d63801423dbe9dfb0029c9  aavmf-code-secure.fd
e14ced26f405fde710077028628063d89ab551b14568cce627ac1985a838ecf1  aavmf-vars-secure.fd
```
