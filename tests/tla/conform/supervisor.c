// The supervisor's decisions about packages, for packages.rs: the functions are the shipped ones,
// which test_tla.py cuts out of system/supervisor/supervisor.c as they are (TYPES and CODE).
#include <stdbool.h>
#include <stddef.h>
#include <string.h>
#define NET_EXTENT 0
#include TYPES
// What they ask is kept in packages.rs for each phone, by verify.rs's own types.
#define package_verify phone_verify
#define package_floor_factory phone_floor_factory
#define package_floor_begin phone_floor_begin
#define package_floor_ran phone_floor_ran
#define package_floor_boots phone_floor_boots
#define package_floor_installs phone_floor_installs
#define package_floor_record_floor phone_floor_record_floor
#define package_floor_load phone_floor_load
#define package_floor_record phone_floor_record
#define package_trial_installed phone_trial_installed
#define package_trial_on phone_trial_on
unsigned package_verify(const void *package, unsigned limit);
void package_floor_factory(unsigned id, unsigned version);
void package_floor_begin(void);
void package_floor_ran(unsigned id, unsigned version);
bool package_floor_boots(unsigned id, unsigned version);
bool package_floor_installs(unsigned id, unsigned version);
unsigned package_floor_record_floor(const unsigned char *record, unsigned bytes, unsigned id);
void package_floor_load(const unsigned char *record, unsigned bytes);
unsigned package_floor_record(unsigned char *out, unsigned room, unsigned id, unsigned version);
void package_trial_installed(void);
bool package_trial_on(void);
unsigned volume_load(void *destination);
bool volume_commit(const void *data, unsigned length, unsigned active);

enum { ROOM = 1 << 14 };
static struct { const struct package *package; } procs[TOTAL];
static const unsigned char *catalog_floors;
static unsigned catalog_floor_bytes, volume_bank, source;
_Alignas(8) unsigned char builtin_catalog[ROOM], supervisor_catalog[ROOM], supervisor_inbox[ROOM];
_Alignas(8) static unsigned char composed[ROOM];
static struct archive *local_catalog = (void *)supervisor_catalog, *new_catalog = (void *)composed;
static const struct package *inbox = (const void *)supervisor_inbox;
#include CODE

// A generation begins (build_group and wire, in short): the boot image's catalog, then the
// installed one over it if there is one that may start. Returns the bank it came from, or 0.
unsigned supervisor_start(void) {
  if (!parse((const void *)builtin_catalog, ROOM)) return ~0u;
  source = 0;
  volume_bank = volume_load(local_catalog);
  if (volume_bank && parse(local_catalog, CATALOG_LIMIT)) source = 3;
  package_floor_begin();
  for (unsigned id = 1; id < TOTAL; id++)
    if (id != PACKAGES && procs[id].package) package_floor_ran(id, package_version(procs[id].package));
  if (source && catalog_floors) package_floor_load(catalog_floors, catalog_floor_bytes);
  return source ? volume_bank : 0;
}
// Back in a generation that began earlier, with the catalog that packages.rs put in
// supervisor_catalog, from this bank.
bool supervisor_resume(unsigned bank) {
  volume_bank = bank;
  source = bank ? 3 : 0;
  return parse((const void *)builtin_catalog, ROOM) && (!bank || parse(local_catalog, CATALOG_LIMIT));
}
// An install (of the package in the inbox) or a removal.
bool supervisor_update(unsigned id, bool remove) { return update_catalog(id, remove); }
