// Standalone synthetic tests. No Libretro core, Windows session or audio device required.
#include "../libretro/retro_audio_queue.h"
#include "../libretro/retro_refill.h"
#include <array>
#include <cassert>
#include <cstdio>

#ifdef NDEBUG
#error Build the queue tests with assertions enabled.
#endif

static void delayed_first_refill(unsigned prebuffer_ms, int expected_start, uint64_t expected_loss) {
    // Reproduce the first eight core batches from the synthetic PS1 run.
    // The endpoint accepts the initial buffer, then no refill for four ticks.
    constexpr size_t endpoint = 970;
    constexpr size_t batches[] = {670, 736, 734, 736, 734, 736, 734, 736};
    PreviewAudioQueue queue(endpoint, 44100, prebuffer_ms);
    std::array<int16_t, 736 * 2> samples{};
    int start = -1;
    size_t produced = 0, submitted = 0;
    for (int i = 0; i < 8; ++i) {
        queue.push(samples.data(), batches[i]);
        produced += batches[i];
        if (start < 0 && queue.ready()) {
            start = i;
            assert(start == expected_start);
            queue.consume(endpoint);
            submitted += endpoint;
        } else if (start >= 0 && i >= start + 4) {
            constexpr size_t refills[] = {882, 441, 882};
            const size_t refill = refills[i - start - 4];
            assert(queue.size() >= refill);
            queue.consume(refill);
            submitted += refill;
        }
        assert(produced == queue.size() + submitted + queue.dropped());
    }
    assert(start == expected_start);
    assert(queue.dropped() == expected_loss);
}

static void stereo_order_and_overflow() {
    // A 48 kHz stream with a 1,124-frame endpoint holds 4,964 frames.
    constexpr size_t endpoint = 1124, limit = 4964, burst = 6000;
    PreviewAudioQueue queue(endpoint, 48000, 0);
    std::array<int16_t, burst * 2> samples{};
    for (size_t i = 0; i < samples.size(); ++i) samples[i] = static_cast<int16_t>(i);
    queue.push(samples.data(), endpoint - 1);
    assert(!queue.ready());
    queue.push(samples.data() + (endpoint - 1) * 2, 1);
    assert(queue.ready());
    queue.push(samples.data() + endpoint * 2, burst - endpoint);
    assert(queue.size() == limit && queue.dropped() == burst - limit);
    queue.consume(endpoint);
    queue.push(samples.data(), endpoint);
    assert(queue.size() == limit && queue.dropped() == burst - limit);
    const auto split = samples.begin() + endpoint * 2;
    assert(std::equal(split, samples.begin() + limit * 2, queue.data()));
    assert(std::equal(samples.begin(), split, queue.data() + (limit - endpoint) * 2));
    queue.consume(queue.size());
    assert(!queue.ready() && queue.size() == 0);

    PreviewAudioQueue full(endpoint, 48000, PreviewAudioQueue::capacity_ms);
    full.push(samples.data(), limit - 1);
    assert(!full.ready());
    full.push(samples.data(), 2);
    assert(full.ready() && full.dropped() == 1);
}

static void refill_before_batch(size_t submitted, uint64_t expected_loss) {
    // The PS1 preview had 388 slots left for 736 incoming stereo frames.
    // Try a missed event, a partial refill and a sufficient refill.
    PreviewAudioQueue queue(970, 44100, 40);
    std::array<int16_t, 4110 * 2> samples{};
    queue.push(samples.data(), 4110);
    BatchTiming batch;
    assert(!batch.first_overflow(388, queue.free_frames()));
    assert(batch.first_overflow(736, queue.free_frames()));
    assert(batch.frames == 736 && batch.free_before == 388);
    queue.consume(submitted);
    queue.push(samples.data(), batch.frames);
    assert(queue.dropped() == expected_loss);
    assert(submitted + queue.size() + queue.dropped() == 4110 + 736);
    // No second poll, even if a later callback would overflow again.
    assert(!batch.first_overflow(1000, queue.free_frames()));
    assert(batch.frames == 736 && batch.free_before == 388);
    BatchTiming next;
    assert(next.first_overflow(1000, queue.free_frames()));
}

static void refill_intervals() {
    using namespace std::chrono_literals;
    RefillLog log(3);
    log.waited(2ms);
    log.pending().gap_ns = 2'010'000;
    log.pending().padding_ns = 3'000;
    log.finish(20us);

    // A timer wake and a missed poll precede a slow core call. The next
    // poll finds the endpoint empty. All three waits belong to this gap.
    log.waited(8ms);
    log.waited(1us);
    log.ran_frame(250us, 139ms);
    log.waited(2us);
    log.pending().trigger = RefillTrigger::poll;
    log.pending().gap_ns = 148'026'000;
    log.pending().padding_ns = 3'000;
    log.finish(10us);

    // A full buffer needs no refill.
    log.waited(5ms);
    log.pending().gap_ns = 5'013'000;
    log.pending().padding_ns = 3'000;
    log.finish(0ns);

    // No event for two frames. A slow pump belongs to the first check
    // that follows it, even when that check occurs in the next frame.
    log.ran_frame(25ms, 60us);
    log.waited(1us);
    log.ran_frame(100us, 50us);
    log.waited(2us);
    log.pending().gap_ns = 25'220'000;
    log.pending().padding_ns = 3'000;
    log.finish(5us);
    const auto& rows = log.rows();
    assert(rows.size() == 4);
    assert(rows[0].previous_refill_ns == 0 && rows[0].other_ns() == 7'000);
    assert(rows[1].trigger == RefillTrigger::poll && rows[1].waits == 3 && rows[1].last_wait_ns == 2'000);
    assert(rows[1].wait_ns == 8'003'000 && rows[1].previous_refill_ns == 20'000);
    assert(rows[1].other_ns() == 140'000'000 && rows[1].refill_ns == 10'000);
    assert(rows[1].pump_ns == 250'000 && rows[1].core_ns == 139'000'000);
    assert(rows[2].trigger == RefillTrigger::event && rows[2].waits == 1 && rows[2].wait_ns == 5'000'000);
    assert(rows[2].previous_refill_ns == 10'000 && rows[2].other_ns() == 0);
    assert(rows[2].refill_ns == 0 && rows[3].previous_refill_ns == 0);
    assert(rows[2].pump_ns == 0 && rows[2].core_ns == 0);
    assert(rows[3].pump_ns == 25'100'000 && rows[3].core_ns == 110'000);
    assert(rows[3].other_ns() - rows[3].pump_ns - rows[3].core_ns == 4'000);
    assert(log.pending().pump_ns == 0 && log.pending().core_ns == 0);
}

int main() {
    delayed_first_refill(PreviewAudioQueue::default_prebuffer_ms, 3, 348);
    delayed_first_refill(20, 2, 0);
    delayed_first_refill(0, 1, 0);
    stereo_order_and_overflow();
    refill_before_batch(0, 348);
    refill_before_batch(147, 201);
    refill_before_batch(441, 0);
    refill_intervals();
    std::puts("Preview audio queue and refill timing tests passed");
}
