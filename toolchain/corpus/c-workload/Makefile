# Build cwork, Breenix's own C workload (lib/work.h describes the program).
#
#   make -f SRC/Makefile SRC=SRC OUT=OUT [CC=...] [HOSTCC=...] [AR=...] [CPPFLAGS=...] [LDFLAGS=...] TARGET
#
# The toolchain suite's c-workload cases run these targets in this order, each
# in its own make:
#   generate            build gen with HOSTCC and write the modules into OUT/gen
#   library             OUT/libwork.a from lib/
#   group-1 .. group-4  the objects of one quarter of the generated modules
#   commands            OUT/libcmds.a from cmd/, and OUT/cmd/main.o
#   link                OUT/libmods.a and OUT/cwork

SRC = .
OUT = build
COUNT = 208
CC = cc
HOSTCC = $(CC)
AR = ar
CPPFLAGS =
CFLAGS = -std=gnu11 -O2 -Wall -Werror
LDFLAGS =
COMPILE = $(CC) $(CFLAGS) -I $(SRC)/lib -I $(OUT)/gen $(CPPFLAGS)

LIB_NAMES := base64 calc lines msort sha256 util
CMD_NAMES := digest selftest text

-include $(OUT)/gen/groups.mk
MODS := $(MODS_1) $(MODS_2) $(MODS_3) $(MODS_4)

LIB_OBJS := $(patsubst %,$(OUT)/lib/%.o,$(LIB_NAMES))
CMD_OBJS := $(patsubst %,$(OUT)/cmd/%.o,$(CMD_NAMES))
MOD_OBJS := $(patsubst %,$(OUT)/mods/%.o,$(MODS)) $(OUT)/mods/table.o
HEADERS := $(SRC)/lib/work.h

.PHONY: generate library commands link group-1 group-2 group-3 group-4

generate: $(OUT)/gen/stamp

$(OUT)/gen/stamp: $(SRC)/gen/gen.c
	mkdir -p $(OUT)/gen
	$(HOSTCC) $(CFLAGS) -o $(OUT)/gen/gen $(SRC)/gen/gen.c
	$(OUT)/gen/gen $(OUT)/gen $(COUNT)
	touch $@

library: $(OUT)/libwork.a
commands: $(OUT)/libcmds.a $(OUT)/cmd/main.o
link: $(OUT)/cwork

# One rule per group: its objects, and a refusal when the generator has not run.
define GROUP
group-$(1): $$(patsubst %,$$(OUT)/mods/%.o,$$(MODS_$(1)))
	test -n "$$(MODS_$(1))" || { echo "cwork: run the generate target first" >&2; exit 1; }
endef
$(foreach group,1 2 3 4,$(eval $(call GROUP,$(group))))

$(OUT)/lib/%.o: $(SRC)/lib/%.c $(HEADERS) | $(OUT)/lib
	$(COMPILE) -c -o $@ $<

$(OUT)/cmd/%.o: $(SRC)/cmd/%.c $(HEADERS) | $(OUT)/cmd
	$(COMPILE) -c -o $@ $<

$(OUT)/mods/%.o: $(OUT)/gen/%.c $(OUT)/gen/mods.h $(HEADERS) | $(OUT)/mods
	$(COMPILE) -c -o $@ $<

$(OUT)/lib $(OUT)/cmd $(OUT)/mods:
	mkdir -p $@

$(OUT)/libwork.a: $(LIB_OBJS)
	rm -f $@
	$(AR) rcs $@ $^

$(OUT)/libcmds.a: $(CMD_OBJS)
	rm -f $@
	$(AR) rcs $@ $^

$(OUT)/libmods.a: $(MOD_OBJS)
	test -n "$(MODS)" || { echo "cwork: run the generate target first" >&2; exit 1; }
	rm -f $@
	$(AR) rcs $@ $^

$(OUT)/cwork: $(OUT)/cmd/main.o $(OUT)/libcmds.a $(OUT)/libmods.a $(OUT)/libwork.a
	$(CC) $(LDFLAGS) -o $@ $^
