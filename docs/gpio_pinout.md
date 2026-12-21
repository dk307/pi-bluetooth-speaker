# Raspberry Pi 4 GPIO Pinout & Peripheral Allocation

Complete BCM GPIO `0–27` mapping for the **Raspberry Pi 4 Model B** speaker appliance, verified against:
- `services/audio-manager/src/amp_gpio.rs` (MA12070P amp control lines)
- `crates/hardware/src/encoder.rs` (EC12 rotary encoder & RGB status LED)
- `crates/hardware/src/temp.rs` (DS18B20 1-Wire temperature sensor)
- `crates/roto-pd/src/lib.rs` (Roto-PD ESP32-S3 UART4 power & telemetry controller)
- Live Pi 4 `/boot/firmware/config.txt` (tracked in [`baseline/boot/firmware/config.txt`](../baseline/boot/firmware/config.txt)) and `pinctrl get 0-27`

---

## 1. Assigned GPIOs (In Use)

| BCM GPIO | Physical Pin | Direction / Alt | Owner / Overlay | Function |
| :--- | :--- | :--- | :--- | :--- |
| **2** | 3 | `ALT0` (`SDA1`) | `dtparam=i2c_arm=on` | I2C1 data — MA12070P amp (`0x20`) + BH1750 light sensor (`0x23`) |
| **3** | 5 | `ALT0` (`SCL1`) | `dtparam=i2c_arm=on` | I2C1 clock — MA12070P amp (`0x20`) + BH1750 light sensor (`0x23`) |
| **4** | 7 | Reserved (external) | Hardware / external | Physically occupied on board (do not use for `UART3`) |
| **8** | 24 | `ALT4` (`TXD4`) | `dtoverlay=uart4` (`/dev/ttyAMA4`) | Roto-PD UART4 TX → ESP32-S3 `GPIO35` (RX) |
| **9** | 21 | `ALT4` (`RXD4`) | `dtoverlay=uart4` (`/dev/ttyAMA4`) | Roto-PD UART4 RX ← ESP32-S3 `GPIO44` (TX) |
| **12** | 32 | Output | `screen-manager` (`encoder`) | Rotary encoder RGB LED **Blue** |
| **14** | 8 | Output | `audio-manager` (`amp_gpio`) | MA12070P `/ENABLE` (active-LOW) — **conflicts with `UART0 TXD0`** |
| **15** | 10 | Output | `audio-manager` (`amp_gpio`) | MA12070P `/MUTE` (active-LOW) — **conflicts with `UART0 RXD0`** |
| **16** | 36 | Output | `screen-manager` (`encoder`) | Rotary encoder RGB LED **Green** |
| **17** | 11 | Output | `audio-manager` (`amp_gpio`) | MA12070P 5 V→20 V **booster enable** |
| **18** | 12 | `ALT0` (`PCM_CLK`) | `dtoverlay=hifiberry-dac` | I2S bit clock |
| **19** | 35 | `ALT0` (`PCM_FS`) | `dtoverlay=hifiberry-dac` | I2S word select / LR clock |
| **20** | 38 | Output | `screen-manager` (`encoder`) | Rotary encoder RGB LED **Red** |
| **21** | 40 | `ALT0` (`PCM_DOUT`) | `dtoverlay=hifiberry-dac` | I2S serial data out |
| **22** | 15 | Input (pull-down) | `screen-manager` (`encoder`) | Rotary encoder **push switch** (active-HIGH to 3.3 V) |
| **23** | 16 | Input (edge IRQ) | `audio-manager` (`amp_gpio`) | MA12070P **error / fault** indicator (LOW = fault) |
| **24** | 18 | Input (pull-up) | `screen-manager` (`encoder`) | Rotary encoder **Phase B** |
| **25** | 22 | Input (pull-up) | `screen-manager` (`encoder`) | Rotary encoder **Phase A** |
| **26** | 37 | Open-drain 1-Wire | `dtoverlay=w1-gpio,gpiopin=26,pullup=0` | DS18B20 temperature sensor |

---

## 2. Free GPIOs

| BCM GPIO | Physical Pin | Notes |
| :--- | :--- | :--- |
| **0** | 27 | `ID_SDA` (HAT EEPROM) — also available as `UART2 TXD2` (`dtoverlay=uart2`) |
| **1** | 28 | `ID_SCL` (HAT EEPROM) — also available as `UART2 RXD2` (`dtoverlay=uart2`) |
| **5** | 29 | Free (`UART3 RXD3` unusable as a pair because GPIO 4 is occupied) |
| **6** | 31 | Free |
| **7** | 26 | Free |
| **10** | 19 | Free (`uart4` `ctsrts` is off by default) |
| **11** | 23 | Free (`uart4` `ctsrts` is off by default) |
| **13** | 33 | Free (`UART5 RXD5` unusable as a pair because GPIO 12 is Blue LED) |
| **27** | 13 | Free |

---

## 3. Pi 4 UART Allocation Summary

| UART | Overlay | Device | TX / RX Pins | Status |
| :--- | :--- | :--- | :--- | :--- |
| `UART0` | *(disabled)* | `/dev/ttyAMA0` | GPIO 14 / 15 (Pins 8 / 10) | **Conflict** with MA12070P `/ENABLE` & `/MUTE` (`audio-manager`) |
| `UART1` | *(mini-UART)* | `/dev/ttyS0` | GPIO 14 / 15 (Pins 8 / 10) | **Conflict** + VPU clock-scaling baud drift |
| `UART2` | `dtoverlay=uart2` | `/dev/ttyAMA2` | GPIO 0 / 1 (Pins 27 / 28) | Free backup PL011 (HAT EEPROM pins; separate from I2C1 on GPIO 2/3) |
| `UART3` | `dtoverlay=uart3` | `/dev/ttyAMA3` | GPIO 4 / 5 (Pins 7 / 29) | **Conflict** (GPIO 4 physically occupied) |
| **`UART4`** | **`dtoverlay=uart4`** | **`/dev/ttyAMA4`** | **GPIO 8 / 9 (Pins 24 / 21)** | **Active — Roto-PD ESP32-S3 (`19200`, `8N1`, no flow control)** |
| `UART5` | `dtoverlay=uart5` | `/dev/ttyAMA5` | GPIO 12 / 13 (Pins 32 / 33) | **Conflict** with rotary encoder Blue LED (GPIO 12) |

> **Note:** `enable_uart=0` is set intentionally in `config.txt` — it only controls the primary UART (`serial0` on GPIO 14/15) and is not needed for `dtoverlay=uart4`.
