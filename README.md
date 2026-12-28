# CardBox ARM

**ARM64 virtual machines on Macs with Apple Silicon, written in Rust.**

> **Do you have an Intel processor?** This version is only for Apple Silicon (M1 and later): use
> [CardBox](https://github.com/LorenzoMontorsi/CardBox) instead.
>
> **Hai un processore Intel?** Questa versione è solo per Apple Silicon (M1 e successivi): usa invece
> [CardBox](https://github.com/LorenzoMontorsi/CardBox).

[English](#english) · [Italiano](#italiano)

## English

CardBox ARM runs ARM64 systems at full speed with Apple's Hypervisor.framework. It is the Apple
Silicon edition of [CardBox](https://github.com/LorenzoMontorsi/CardBox), which runs PC (x86)
systems on Windows, Linux and Intel Macs: a project of its own, with only what ARM needs.

**What works**

| System | Tested |
|---|---|
| Debian 13 (arm64) | installation, network, sound |
| Fedora 45 Xfce (aarch64) | live, installation, desktop, network, sound |
| Windows 11 Pro for ARM | installation, Secure Boot, TPM 2.0, network, sound |

- UEFI, up to 8 processors, snapshots and clones of machines that are off, NAT network, HD Audio.
- Linux gets virtio devices; Windows gets NVMe, USB and a TPM, which it knows without drivers.

**What does not, yet**

- PC (x86) systems: only ARM64 images boot.
- The screen of Windows stays at 800x600, without graphics acceleration.
- Shared folders, shared clipboard, bridged network, saved states.
- "Power off" pulls the plug: shut the system down from inside when you can.
- Tested on an M2 only.

**Install.** Download the zip from the releases, open it and move *CardBox ARM* to Applications. It
is not signed with a paid certificate, so macOS stops it the first time: open *System Settings →
Privacy & Security* and choose *Open Anyway*. It needs macOS 15 or later.

**Build.** With [Rust](https://rustup.rs) installed:

```sh
scripts/build-app.sh   # dist/CardBox ARM.app
scripts/check.sh       # all the checks
```

**Command line.** The same machines, without the manager (they are in `~/CardBox ARM VMs`):

```sh
cardbox_arm create Debian --memory 2048 --cpus 2 --disk-size 25600 --iso debian-arm64.iso
cardbox_arm create Win11 --windows --memory 4096 --cpus 4 --disk-size 65536 --iso win11-arm64.iso
cardbox_arm start Debian      # the serial console is here; Ctrl-] powers off
cardbox_arm view Debian       # opens the window
```

The program is inside the app: `CardBox ARM.app/Contents/MacOS/cardbox_arm`.

## Italiano

CardBox ARM fa girare sistemi ARM64 a piena velocità con Hypervisor.framework di Apple. È l'edizione
Apple Silicon di [CardBox](https://github.com/LorenzoMontorsi/CardBox), che fa girare sistemi per PC
(x86) su Windows, Linux e Mac Intel: un progetto a sé, con solo quello che serve ad ARM.

**Cosa funziona**

| Sistema | Provato |
|---|---|
| Debian 13 (arm64) | installazione, rete, audio |
| Fedora 45 Xfce (aarch64) | live, installazione, desktop, rete, audio |
| Windows 11 Pro per ARM | installazione, Secure Boot, TPM 2.0, rete, audio |

- UEFI, fino a 8 processori, snapshot e cloni a macchina spenta, rete NAT, HD Audio.
- Linux ha dispositivi virtio; Windows ha NVMe, USB e un TPM, che conosce senza driver.

**Cosa ancora no**

- I sistemi per PC (x86): si avviano solo immagini ARM64.
- Lo schermo di Windows resta a 800x600, senza accelerazione grafica.
- Cartelle condivise, appunti condivisi, rete con ponte, stati salvati.
- «Spegni» stacca la spina: quando puoi, spegni il sistema dall'interno.
- Provato solo su un M2.

**Installazione.** Scarica lo zip dalle release, aprilo e sposta *CardBox ARM* in Applicazioni. Non è
firmata con un certificato a pagamento, quindi la prima volta macOS la blocca: apri *Impostazioni di
Sistema → Privacy e sicurezza* e scegli *Apri comunque*. Serve macOS 15 o successivo.

**Compilazione.** Con [Rust](https://rustup.rs) installato:

```sh
scripts/build-app.sh   # dist/CardBox ARM.app
scripts/check.sh       # tutti i controlli
```

**Riga di comando.** Le stesse macchine, senza il manager (stanno in `~/CardBox ARM VMs`): vedi gli
esempi qui sopra. Il programma è dentro l'app: `CardBox ARM.app/Contents/MacOS/cardbox_arm`.

## License / Licenza

MIT or/o Apache-2.0. The UEFI firmware has its own licenses / Il firmware UEFI ha le sue licenze:
[firmware/README.md](firmware/README.md).
