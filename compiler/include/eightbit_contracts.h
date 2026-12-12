#ifndef EIGHTBIT_CONTRACTS_H
#define EIGHTBIT_CONTRACTS_H

/* Predicates must be pure: no calls, writes, increments or volatile reads.
 * ASSUME supplies a precondition, checked in native debug-contract mode.
 * PROVE requires a compile-time proof in the native compiler. Host debug
 * builds check both using ordinary assert.
 * ASSERT is a runtime check and, like standard assert, disappears with NDEBUG.
 * Native ASSUME and PROVE retain their meaning even in release builds. */
#ifdef __EIGHTBIT__
#define EIGHTBIT_ASSUME(predicate) __eightbit_assume(predicate)
#define EIGHTBIT_PROVE(predicate) __eightbit_prove(predicate)
#ifdef NDEBUG
#define EIGHTBIT_ASSERT(predicate) ((void)0)
#else
#define EIGHTBIT_ASSERT(predicate) __eightbit_assert(predicate)
#endif
#else
#include <assert.h>
#define EIGHTBIT_ASSUME(predicate) assert(predicate)
#define EIGHTBIT_PROVE(predicate) assert(predicate)
#define EIGHTBIT_ASSERT(predicate) assert(predicate)
#endif

#endif
