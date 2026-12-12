/* Hosted address space for ordinary GCC/Clang builds. Link exactly one copy.
 * Native 16-bit targets use physical addresses and allocate no backing buffer.
 */
#include <stdint.h>
#include <eightbit.h>

#if !EIGHTBIT_DIRECT_MEMORY
volatile uint8_t eightbit_memory[65536UL];
#endif
