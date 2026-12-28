<div align="center">

<img src="docs/img/logo.svg" width="110" alt="">

# CardBox ARM

**ARM64 virtual machines on Macs with Apple Silicon, written in Rust.**<br>
Linux and Windows 11 in a window on your Mac, at full speed.

<sub><a href="#%EF%B8%8F-download--scarica">Download</a> · <a href="#english">English</a> · <a href="#italiano">Italiano</a> · <a href="firmware/README.md">Firmware</a> · <a href="https://github.com/LorenzoMontorsi/CardBox">CardBox for Intel / per Intel</a></sub>

<img src="docs/img/fedora.png" width="820" alt="Fedora in a CardBox ARM window">

</div>

> **Do you have an Intel processor?** This version is only for Apple Silicon (M1 and later): use [**CardBox**](https://github.com/LorenzoMontorsi/CardBox) instead.
>
> **Hai un processore Intel?** Questa versione è solo per Apple Silicon (M1 e successivi): usa invece [**CardBox**](https://github.com/LorenzoMontorsi/CardBox).

## ⬇️ Download / Scarica

**EN —** Grab the latest build from the [**v0.1.0 release**](https://github.com/LorenzoMontorsi/CardBoxARM/releases/latest). There is nothing else to download, apart from the ARM64 ISO of the system you want.

**IT —** Scarica l'ultima build dalla [**release v0.1.0**](https://github.com/LorenzoMontorsi/CardBoxARM/releases/latest). Non serve scaricare altro, a parte la ISO ARM64 del sistema che vuoi.

| Platform / Piattaforma | File | Install / Installazione |
|---|---|---|
| Mac, Apple Silicon, macOS 15+ | `CardBox_arm-0.1.0-macos-arm64.zip` | open it and move *CardBox ARM* to Applications / aprilo e sposta *CardBox ARM* in Applicazioni |

- **Not signed with a paid certificate / Non firmato con un certificato a pagamento** — macOS stops it the first time: *System Settings → Privacy & Security → Open Anyway* / la prima volta macOS lo blocca: *Impostazioni di Sistema → Privacy e sicurezza → Apri comunque*.

---

# English

## Features

<table>
<tr>
<td width="33%" valign="top"><h3>⚡ Fast</h3>Hardware acceleration with Apple's Hypervisor.framework, up to 8 processors.</td>
<td width="33%" valign="top"><h3>🔒 Windows 11 ready</h3>UEFI, Secure Boot and TPM 2.0. It installs with no tricks and no extra drivers.</td>
<td width="33%" valign="top"><h3>🐧 Linux</h3>Virtio disk, network and screen, which Linux knows already.</td>
</tr>
<tr>
<td valign="top"><h3>📸 Snapshots and clones</h3>Of machines that are off, without copying the disks for a snapshot.</td>
<td valign="top"><h3>🌐 Networking</h3>NAT, with no administrator rights.</td>
<td valign="top"><h3>🔊 Audio</h3>Output and, if you allow it, the microphone.</td>
</tr>
<tr>
<td valign="top"><h3>🪟 Separate window</h3>Close the window and the machine goes on; open it again when you like.</td>
<td valign="top"><h3>⌨️ Serial console</h3>In the manager, next to the settings.</td>
<td valign="top"><h3>🖥️ Command line</h3>The same machines, without the manager.</td>
</tr>
</table>

<table>
<tr>
<td width="50%"><img src="docs/img/manager.png" alt="CardBox ARM manager: the details of a machine"></td>
<td width="50%"><img src="docs/img/windows11.jpg" alt="The desktop of Windows 11 for ARM"></td>
</tr>
<tr>
<td align="center"><sub>The manager</sub></td>
<td align="center"><sub>Windows 11 for ARM</sub></td>
</tr>
</table>

## Getting started

1. **Create** a machine with *Nuova* (New): choose Linux or Windows 11, the ARM64 ISO, memory and disk.
2. **Start** it with *Avvia* (Start) and install the system in the window.
3. **Eject** the ISO in the settings once the system is installed.

The interface is in Italian for now.

<details>
<summary><b>Building from source</b></summary>

With [Rust](https://rustup.rs) installed:

```sh
git clone https://github.com/LorenzoMontorsi/CardBoxARM.git
cd CardBoxARM
scripts/build-app.sh   # dist/CardBox ARM.app
scripts/check.sh       # all the checks
```

</details>

<details>
<summary><b>Command line</b></summary>

The program is inside the app: `CardBox ARM.app/Contents/MacOS/cardbox_arm`.

```sh
cardbox_arm create Debian --memory 2048 --cpus 2 --disk-size 25600 --iso debian-arm64.iso
cardbox_arm create Win11 --windows --memory 4096 --cpus 4 --disk-size 65536 --iso win11-arm64.iso
cardbox_arm start Debian      # the serial console is here; Ctrl-] powers off
cardbox_arm view Debian       # opens the window
```

</details>

<details>
<summary><b>Where the machine files live</b></summary>

In `~/CardBox ARM VMs`. Change the folder with `--home` or the `CARDBOX_ARM_HOME` variable.

</details>

## Where it runs

| Computer | Runs via | Status |
|---|---|:---:|
| Mac with Apple Silicon | Hypervisor.framework | ✅ |
| Mac, Windows or Linux on Intel/AMD | see [CardBox](https://github.com/LorenzoMontorsi/CardBox) | — |

Tested on an M2 only.

**Tested as guests:** Windows 11 Pro for ARM, Debian 13, Fedora 45 (Xfce).

**Not there yet:** PC (x86) systems, shared folders and clipboard, bridged network, saved states. The screen of Windows stays at 800x600, without graphics acceleration. "Power off" pulls the plug: shut the system down from inside when you can.

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), your choice. The UEFI firmware (edk2) has its own licenses: details in [firmware](firmware/README.md).

---

# Italiano

## Funzioni

<table>
<tr>
<td width="33%" valign="top"><h3>⚡ Veloce</h3>Accelerazione hardware con Hypervisor.framework di Apple, fino a 8 processori.</td>
<td width="33%" valign="top"><h3>🔒 Pronto per Windows 11</h3>UEFI, Secure Boot e TPM 2.0. Si installa senza trucchi e senza driver aggiuntivi.</td>
<td width="33%" valign="top"><h3>🐧 Linux</h3>Disco, rete e schermo virtio, che Linux conosce già.</td>
</tr>
<tr>
<td valign="top"><h3>📸 Snapshot e cloni</h3>A macchina spenta; gli snapshot non copiano i dischi.</td>
<td valign="top"><h3>🌐 Rete</h3>NAT, senza permessi di amministratore.</td>
<td valign="top"><h3>🔊 Audio</h3>Uscita e, se lo permetti, microfono.</td>
</tr>
<tr>
<td valign="top"><h3>🪟 Finestra separata</h3>Chiudi la finestra e la macchina va avanti; la riapri quando vuoi.</td>
<td valign="top"><h3>⌨️ Console seriale</h3>Nel manager, accanto alle impostazioni.</td>
<td valign="top"><h3>🖥️ Riga di comando</h3>Le stesse macchine, senza il manager.</td>
</tr>
</table>

<table>
<tr>
<td width="50%"><img src="docs/img/manager.png" alt="Il manager di CardBox ARM: i dettagli di una macchina"></td>
<td width="50%"><img src="docs/img/windows11.jpg" alt="Il desktop di Windows 11 per ARM"></td>
</tr>
<tr>
<td align="center"><sub>Il manager</sub></td>
<td align="center"><sub>Windows 11 per ARM</sub></td>
</tr>
</table>

## Per iniziare

1. **Crea** una macchina con *Nuova*: scegli Linux o Windows 11, la ISO ARM64, memoria e disco.
2. **Avvia** e installa il sistema nella finestra.
3. **Espelli** la ISO dalle impostazioni, a sistema installato.

<details>
<summary><b>Compilare dai sorgenti</b></summary>

Con [Rust](https://rustup.rs) installato:

```sh
git clone https://github.com/LorenzoMontorsi/CardBoxARM.git
cd CardBoxARM
scripts/build-app.sh   # dist/CardBox ARM.app
scripts/check.sh       # tutti i controlli
```

</details>

<details>
<summary><b>Riga di comando</b></summary>

Il programma è dentro l'app: `CardBox ARM.app/Contents/MacOS/cardbox_arm`.

```sh
cardbox_arm create Debian --memory 2048 --cpus 2 --disk-size 25600 --iso debian-arm64.iso
cardbox_arm create Win11 --windows --memory 4096 --cpus 4 --disk-size 65536 --iso win11-arm64.iso
cardbox_arm start Debian      # la console seriale è qui; Ctrl-] spegne
cardbox_arm view Debian       # apre la finestra
```

</details>

<details>
<summary><b>Dove sono i file della macchina</b></summary>

In `~/CardBox ARM VMs`. Per cambiare cartella usa `--home` o la variabile `CARDBOX_ARM_HOME`.

</details>

## Dove funziona

| Computer | Esecuzione | Stato |
|---|---|:---:|
| Mac con Apple Silicon | Hypervisor.framework | ✅ |
| Mac, Windows o Linux su Intel/AMD | vedi [CardBox](https://github.com/LorenzoMontorsi/CardBox) | — |

Provato solo su un M2.

**Provati come sistemi ospiti:** Windows 11 Pro per ARM, Debian 13, Fedora 45 (Xfce).

**Cosa manca ancora:** i sistemi per PC (x86), cartelle e appunti condivisi, rete con ponte, stati salvati. Lo schermo di Windows resta a 800x600, senza accelerazione grafica. «Spegni» stacca la spina: quando puoi, spegni il sistema dall'interno.

## Licenza

[MIT](LICENSE-MIT) oppure [Apache 2.0](LICENSE-APACHE), a scelta. Il firmware UEFI (edk2) ha le sue licenze: dettagli in [firmware](firmware/README.md).
