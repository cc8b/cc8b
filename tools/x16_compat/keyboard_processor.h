// Declarations required by the public X16 fork at a5ddb806.
// The fork's keyboard_processor.cpp implements the queue and translation.
#ifndef CC8B_X16_KEYBOARD_PROCESSOR_H
#define CC8B_X16_KEYBOARD_PROCESSOR_H

#include <stddef.h>
#include <stdint.h>
#include <string>
#include <vector>

enum : uint8_t { INPUT_TYPE_KEYBOARD, INPUT_TYPE_JOYSTICK, INPUT_TYPE_WAIT };
enum class DisplayMode { PETSCII, ASCII };
enum class KeyboardMode { ASCII, PETSCII, RAW };

// Field order matches the aggregate initializer in InputEventQueue::add_event.
struct InputEvent {
    uint8_t type;
    uint8_t is_down;
    char ch;
    uint16_t code;
    uint32_t wait_ms;
};

class InputEventQueue {
public:
    explicit InputEventQueue(size_t initial_capacity);
    ~InputEventQueue();
    bool add_event(uint8_t type, uint16_t code, char ch, uint8_t is_down, uint32_t wait_ms);
    size_t size() const;
    const InputEvent& operator[](size_t index) const;

private:
    std::vector<InputEvent> events;
};

InputEventQueue* create_input_queue(size_t initial_capacity = 0);
bool translate_ascii_to_events(const std::string& input, InputEventQueue* queue,
                               int typing_rate_ms, DisplayMode mode);
void submit_input_queue(InputEventQueue* queue);
extern "C" void process_input_event_queues(void);

struct ProcessedKeyboardData {
    bool success = false;
    std::string error_message;
    size_t total_characters = 0;
    uint32_t total_pause_time_ms = 0;
    std::vector<uint32_t> pause_durations;
};

ProcessedKeyboardData process_joystick_input(const std::string& input, int joystick_num);

#endif
