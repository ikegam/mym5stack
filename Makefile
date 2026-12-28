# M5Stack Tab5 / M5Paper firmware
#
#   make fwup BOARD=tab5            build + flash + serial monitor
#   make fwup BOARD=paper PORT=/dev/ttyUSB0
#   make fwup-tab5 / fwup-paper     shorthand
#   make fwup BOARD=paper APP=sketch  another app (src/bin/<APP>.rs)
#   make help                       list all targets

# WIFI_SSID / WIFI_PASS etc. (see .env.example)
-include .env
export WIFI_SSID WIFI_PASS
# E220 addresses for APP=lora_range: this dongle's own, and the one at home
# LORA_HOSTS names the stations, such as 1=lager,2=session,3=tab5
# LORA_BEACON is the value (0 to 15) that APP=lora0 sends; without it, none
export LORA_SELF LORA_HOME LORA_HOSTS LORA_BEACON

# espup / espflash / ldproxy live here after `make setup`
export PATH := $(HOME)/.cargo/bin:$(PATH)

# Fetch ESP-IDF tools from Espressif's mirror (GitHub release downloads can be very slow)
export IDF_GITHUB_ASSETS ?= dl.espressif.com/github_assets

BOARD   ?= tab5
PROFILE ?= release
PORT    ?=
BAUD    ?=
# Where `make records` puts the files
OUT     ?= lora-records
MONITOR ?= 1
# Which binary to build: empty = the board's main app, or a src/bin/ name (sketch, news, lora_range)
APP     ?=

ifeq ($(BOARD),tab5)
  TARGET := riscv32imafc-esp-espidf
  CHIP   := esp32p4
  CRATE  := m5-tab5
else ifeq ($(BOARD),paper)
  TARGET := xtensa-esp32-espidf
  CHIP   := esp32
  CRATE  := m5-paper
else
  $(error unknown BOARD '$(BOARD)' (expected: tab5 | paper))
endif

BOARD_DIR  := boards/$(BOARD)
OUT_DIR    := $(BOARD_DIR)/target/$(TARGET)/$(PROFILE)
BIN        := $(if $(APP),$(APP),$(CRATE))
ELF        := $(OUT_DIR)/$(BIN)
PARTITIONS := partitions.csv
FLASH_SIZE := 16mb
IMAGE      := $(OUT_DIR)/$(BIN)-$(BOARD).bin
# Bootloader built by esp-idf-sys for this exact sdkconfig (chip revision etc.)
BOOTLOADER  = $(shell ls -t $(OUT_DIR)/build/esp-idf-sys-*/out/build/bootloader/bootloader.bin 2>/dev/null | head -1)

CARGO_FLAGS := $(if $(filter release,$(PROFILE)),--release,)
PORT_ARG    := $(if $(PORT),--port $(PORT),)
BAUD_ARG    := $(if $(BAUD),--baud $(BAUD),)
MONITOR_ARG := $(if $(filter 1,$(MONITOR)),--monitor,)

# espup's export script provides LIBCLANG_PATH (bindgen) and the Xtensa toolchain
ESP_ENV := $(wildcard $(HOME)/export-esp.sh)
WITH_ENV = $(if $(ESP_ENV),. $(ESP_ENV) && ,)

FLASH_OPTS = --chip $(CHIP) --partition-table $(PARTITIONS) --flash-size $(FLASH_SIZE) \
             $(if $(BOOTLOADER),--bootloader $(BOOTLOADER),)

.PHONY: help setup build fwup flash monitor image erase info records test preview llm-model clean distclean \
        fwup-tab5 fwup-paper build-tab5 build-paper build-all

help:
	@echo "Usage: make <target> [BOARD=tab5|paper] [APP=sketch|news|lora_range] [PORT=/dev/ttyACM0] [PROFILE=release|debug]"
	@echo ""
	@echo "  setup        install espup/espflash/ldproxy and Rust toolchains (once)"
	@echo "  build        build firmware for BOARD"
	@echo "  fwup         build + flash + monitor (MONITOR=0 to skip monitor)"
	@echo "  flash        flash the last build without rebuilding"
	@echo "  monitor      open serial monitor"
	@echo "  records      copy the LoRa records from the Tab5 (OUT=dir)"
	@echo "  image        write a merged .bin (for web flashers / esptool)"
	@echo "  erase        erase the whole flash"
	@echo "  info         show chip/board info"
	@echo "  test         run host unit tests for common/ and sparsexml/"
	@echo "  preview      render the M5Paper screen with fake data to preview.png"
	@echo "  llm-model    download + int8-quantize stories15M (en, ja) into llm/ (copy to the Tab5 SD card)"
	@echo "  clean        cargo clean for BOARD"
	@echo ""
	@echo "  fwup-tab5 / fwup-paper / build-tab5 / build-paper / build-all"

setup:
	cargo install --locked espup espflash ldproxy
	espup install --targets esp32
	rustup toolchain install nightly --component rust-src
	@echo ""
	@echo "Done. Add your user to the serial group if flashing fails with EACCES:"
	@echo "  sudo usermod -aG uucp $$USER   (Arch)   /   dialout (Debian/Ubuntu)"

# pipeattach compiles one C file, and cargo cannot find ESP-IDF's compiler by
# itself. ESP-IDF's first build installs it: if that stops here, run make again.
export CC_riscv32imafc_esp_espidf ?= $(lastword $(sort $(wildcard \
	$(HOME)/.espressif/tools/riscv32-esp-elf/*/riscv32-esp-elf/bin/riscv32-esp-elf-gcc)))
# ESP-IDF passes floats in registers on the ESP32-P4; the cc crate assumes not.
export CFLAGS_riscv32imafc_esp_espidf ?= -mabi=ilp32f

build:
	@# esp-idf-sys doesn't watch C components; it does watch sdkconfig.defaults,
	@# so touching that makes it rerun ESP-IDF's (incremental) build.
	@if [ -d $(BOARD_DIR)/components ] && [ -n "$$(find $(BOARD_DIR)/components -type f -newer $(BOARD_DIR)/sdkconfig.defaults)" ]; then \
		touch $(BOARD_DIR)/sdkconfig.defaults; fi
	cd $(BOARD_DIR) && $(WITH_ENV) cargo build $(CARGO_FLAGS) --bin $(BIN)

fwup: build flash

flash:
	@test -f $(ELF) || { echo "no firmware at $(ELF); run 'make build BOARD=$(BOARD)' first"; exit 1; }
	espflash flash $(PORT_ARG) $(BAUD_ARG) $(FLASH_OPTS) $(MONITOR_ARG) $(ELF)

# The Tab5's measurement records (APP=lora_range), over USB while it runs
records:
	ruby tools/lora_records.rb --port $(or $(PORT),/dev/ttyACM0) --out $(OUT)

monitor:
	espflash monitor $(PORT_ARG) --chip $(CHIP) $(if $(wildcard $(ELF)),--elf $(ELF),)

image: build
	espflash save-image --merge $(FLASH_OPTS) $(ELF) $(IMAGE)
	@echo "wrote $(IMAGE)"

erase:
	espflash erase-flash $(PORT_ARG) --chip $(CHIP)

info:
	espflash board-info $(PORT_ARG) --chip $(CHIP)

test:
	cd common && cargo test --all-features
	cd sparsexml && cargo test

preview:
	cd common && cargo run -q --example preview -- ../preview.pgm --active
	@if command -v magick >/dev/null; then magick preview.pgm preview.png && rm preview.pgm && echo "wrote preview.png"; fi

LLM_DIR := llm
LLM_URL := https://huggingface.co/karpathy/tinyllamas/resolve/main/stories15M.bin
TOK_URL := https://github.com/karpathy/llama2.c/raw/master/tokenizer.bin
# Japanese: opsbr/stories15M-ja (same shape, trained on TinyStories-JA), MIT
LLM_JA_URL := https://huggingface.co/opsbr/stories15M-ja/resolve/main/model.bin
TOK_JA_URL := https://huggingface.co/opsbr/stories15M-ja/resolve/main/tokenizer.bin

llm-model:
	mkdir -p $(LLM_DIR)
	test -f $(LLM_DIR)/stories15M.bin || curl -fL -o $(LLM_DIR)/stories15M.bin $(LLM_URL)
	test -f $(LLM_DIR)/tokenizer.bin || curl -fL -o $(LLM_DIR)/tokenizer.bin $(TOK_URL)
	test -f $(LLM_DIR)/stories15M-ja.bin || curl -fL -o $(LLM_DIR)/stories15M-ja.bin $(LLM_JA_URL)
	test -f $(LLM_DIR)/tokenizer-ja.bin || curl -fL -o $(LLM_DIR)/tokenizer-ja.bin $(TOK_JA_URL)
	cd common && cargo run -q --release --example llm -- quantize ../$(LLM_DIR)/stories15M.bin ../$(LLM_DIR)/stories15M.q8
	cd common && cargo run -q --release --example llm -- quantize ../$(LLM_DIR)/stories15M-ja.bin ../$(LLM_DIR)/stories15M-ja.q8
	@echo "copy the .q8 and tokenizer*.bin files in $(LLM_DIR)/ to the root of the Tab5 microSD card (FAT32);"
	@echo "the Japanese model is used when present"

clean:
	cd $(BOARD_DIR) && cargo clean

distclean:
	rm -rf boards/*/target boards/*/.embuild common/target sparsexml/target

fwup-%:
	$(MAKE) fwup BOARD=$*

build-%:
	$(MAKE) build BOARD=$*

build-all: build-tab5 build-paper
