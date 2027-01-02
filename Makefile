# Usage: make SLIDE=/path/to/slide.mrxs
all:
	$(if $(SLIDE),,$(error set SLIDE=/path/to/slide.mrxs))
	cargo run read "$(SLIDE)"  0 0 129 307 --level 9 --all --out out/all_channels.png
	cargo run read "$(SLIDE)"  1000 1000 1000 1000 --level 7 --all --out out/all_channels.png
