# Guest Additions

Content of the CD that the manager inserts with "Guest Additions" (or
`cardbox_arm cdrom <vm> --additions`). The crate `cardbox-additions` embeds the files and
writes the ISO image. If the one inside the
program cannot be used, it downloads the same CD from the release on GitHub and checks its SHA-256.

Contenuto del CD che il manager inserisce con «Guest Additions» (o con
`cardbox_arm cdrom <vm> --additions`). Il crate `cardbox-additions` incorpora i file e scrive
l'immagine ISO. Se quella dentro il programma non si può usare, scarica lo stesso CD dalla
release su GitHub e ne controlla lo SHA-256.

| Folder / Cartella | Project / Progetto | License / Licenza |
|---|---|---|
| `windows/vio*` | [virtio-win](https://github.com/virtio-win/kvm-guest-drivers-windows) 0.1.302, ARM64: vioserial, viofs, viogpudo | BSD-3-Clause |
| `windows/spice-vdagent-x64-0.13.0.msi` | [vd_agent, nefarius fork](https://github.com/nefarius/vd_agent) | GPL-2.0-or-later |
| `windows/winfsp-2.2.26323.msi` | [WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp) | GPL-3.0 with a free-software exception |

Everything is original and unmodified. The driver catalogs are signed by Microsoft ("Windows
Hardware Compatibility Publisher"), so they install with Secure Boot on and without test mode. The
sources of the agent are on the CD, as the GPL asks. / Tutto è originale e non modificato. I
cataloghi dei driver sono firmati da Microsoft, quindi si installano con Secure Boot attivo e senza
modalità test. I sorgenti dell'agente sono nel CD, come chiede la GPL.

```
36ce01f9eedbbe6842b7fb4bedc79d7d4f71983e8aceb6877b46a07b331c7e19  winfsp-2.2.26323.msi
01ece947b86b83c7f777ef9548b4bc61cfd783d0bd2ed99160cdee77686b62de  spice-vdagent-x64-0.13.0.msi
ffea1c8254fa06d3ebb12059586b41feccb17f11ba787398f875baa1fba47fc3  vdagent-win-0.13.0.tar.xz
```
