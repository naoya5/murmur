#include <stdbool.h>
#include <stdint.h>
void qa_reset(void);
void qa_select(void);
void qa_changed(void);
uint64_t qa_begin(uint8_t action, uint64_t nonce, int64_t utc, uint64_t tick);
int64_t qa_bound(uint64_t ticket, bool last);
bool qa_row(uint64_t ticket, uint64_t series, int64_t start, int64_t end, bool eligible);
bool qa_finish(uint64_t ticket, bool available, int64_t utc, uint64_t tick, bool fixture_exists);
uint64_t qa_notice(void);
uint64_t qa_choice(uint32_t index);
int64_t qa_time(uint32_t index);
