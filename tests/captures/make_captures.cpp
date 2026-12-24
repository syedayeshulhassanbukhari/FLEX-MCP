// Makes the sample MicroProfiler captures that tests/capture.mjs analyzes. Not part of the server's build.
// Needs Roblox's LibMP (https://github.com/Roblox/libmp, MIT). With REPO=<its folder>, for example with zig:
//   zig c++ -std=c++17 -O2 -DNDEBUG -I$REPO/src -I$REPO/src/dependencies -I$REPO/src/tests/cpp make_captures.cpp
//     $REPO/src/{gprx_container,mp_api,ntd_stdlib,dependencies/support}/*.cpp -o make_captures && ./make_captures <folder>

#include "gprx_container/stream_processor.h"
#include "gprx_container/block.h"
#include "mp_api/c_api.h"
#include "roundtrip_capture_builder.h"

#include <cstdint>
#include <deque>
#include <fstream>
#include <functional>
#include <string>
#include <vector>

using namespace LibMP;

struct Log { uint32_t thread; std::vector<uint64_t> entries; };
struct Frame { uint32_t absolute; uint64_t start, end; bool paused, incomplete; std::vector<Log> logs; };
struct Timer { uint32_t id; const char* name; uint32_t group; bool user; };

const char* const kGroupNames[] = {"", "Script", "Physics", "Render", "Network", "Jobs", "Sleep", "LuaBridge", "Empty"};
const Timer kTimers[] = {
    {1, "Frame", 5, false}, {2, "heartbeatInternal", 1, false}, {3, "physicsStepped", 2, false}, {4, "Present", 3, false}, {5, "Perform", 3, false},
    {6, "ProcessPackets", 4, false}, {7, "Sleep", 6, false}, {8, "Idle", 5, false}, {9, "MyModule \"update\"", 1, true}, {10, "Bridge.call", 7, false},
    {11, "Schwärme bewegen", 1, true}, {12, "solve", 2, false}, {13, "broadphase", 2, false}, {14, "drawShadows", 3, false}, {15, "GpuPass", 3, false}, {16, "", 8, false},
};
const char* const kThreadNames[] = {"", " RBX Main ", "RBX Worker A", "RBX Worker B", "GPU"};
constexpr uint32_t kGpu = 4;
constexpr float kTickMs = 0.0001f, kGpuTickMs = 0.000001f; // 0.1 us and 1 ns

uint32_t seed = 1;
uint32_t random_below(uint32_t limit) { seed = static_cast<uint32_t>(uint64_t{seed} * 48271 % 2147483647); return seed % limit; }
uint64_t entry(uint64_t type, uint32_t timer, uint64_t tick) { return MicroProfilerLogMakeEntry(type, timer, tick); }

// Nested scopes that fill [from, to] of one thread.
void scopes(std::vector<uint64_t>& out, uint64_t from, uint64_t to, int depth, int width)
{
    for (int i = 0; i < width; ++i)
    {
        const uint64_t step = (to - from) / width, a = from + step * i + random_below(static_cast<uint32_t>(step / 8 + 1)), b = from + step * (i + 1) - random_below(static_cast<uint32_t>(step / 4 + 1));
        const uint32_t timer = depth == 0 && random_below(4) == 0 ? 7 : 2 + random_below(13);
        out.push_back(entry(MP_LOG_ENTER, timer, a));
        if (depth < 4 && b > a + 100 && random_below(3))
            scopes(out, a + 5, b - 5, depth + 1, 1 + random_below(3));
        out.push_back(entry(MP_LOG_LEAVE, timer, b));
    }
}

// `present`: every n-th frame is drawn, 0 for none. `gap`: absolute frame numbers skip after half the frames.
std::vector<Frame> make_frames(uint32_t count, uint64_t ticks, uint32_t present, int width, bool odd)
{
    std::vector<Frame> frames;
    uint64_t now = uint64_t{1} << 33; // more than 32 bits
    for (uint32_t i = 0; i < count; ++i)
    {
        const uint64_t length = i % 37 == 20 ? ticks * 3 : ticks + random_below(static_cast<uint32_t>(ticks / 10));
        Frame frame{1000 + i, now, now + length, odd && i == 12, odd && i == count - 1, {}};
        for (uint32_t thread = 1; thread <= 3; ++thread)
        {
            if (odd && (i < 2 || (thread == 3 && i % 2)))
                continue;
            Log log{thread, {}};
            if (odd && thread == 2 && i % 10 == 4)
                log.entries.push_back(entry(MP_LOG_ENTER, 9, now + 10)); // runs into the next frames
            else if (odd && thread == 2 && i % 10 == 6)
                log.entries.push_back(entry(MP_LOG_LEAVE, 9, now + 50));
            if (odd && thread == 3 && i % 14 == 0)
                log.entries.push_back(entry(MP_LOG_LEAVE, 12, now + 20)); // was never entered
            if (thread == 1)
                log.entries.push_back(entry(MP_LOG_ENTER, 1, now + 60));
            scopes(log.entries, now + 100, now + length - 200, 0, width);
            if (thread == 1 && present && i % present == 0)
            {
                log.entries.push_back(entry(MP_LOG_ENTER, 4, now + length - 150));
                log.entries.push_back(entry(MP_LOG_LEAVE, 4, now + length - 90));
            }
            if (thread == 1)
                log.entries.push_back(entry(MP_LOG_LEAVE, 1, now + length - 40));
            frame.logs.push_back(std::move(log));
        }
        if (i >= 2 || !odd)
            frame.logs.push_back({kGpu, {entry(MP_LOG_ENTER, 15, now * 100 % 0xffffffffffff), entry(MP_LOG_LEAVE, 15, now * 100 % 0xffffffffffff + 700000)}});
        frames.push_back(std::move(frame));
        now += length;
    }
    return frames;
}

template <class Writer>
void put_names(Writer& live)
{
    for (uint32_t g = 1; g < countof(kGroupNames); ++g)
    {
        live.BuildTable([&](auto& b) { return TypesNtd::CreateGroupDescDirect(b, g, kGroupNames[g], 0x123456, false); });
        live.SetUid(QueryEx::GroupDesc_u24GroupId, true, g);
        live.PutTable();
    }
    live.SetUid(QueryEx::GroupIdMax);
    live.PutU32(countof(kGroupNames) - 1);
    for (const Timer& timer : kTimers)
    {
        live.BuildTable([&](auto& b) { return TypesNtd::CreateTimerDescDirect(b, timer.id, timer.name, timer.group, 0x654321, timer.user); });
        live.SetUid(QueryEx::TimerDesc_u24TimerId, true, timer.id);
        live.PutTable();
        live.SetUid(QueryEx::TimerIds);
        live.PutArrayU32(timer.id);
    }
    for (uint32_t t = 1; t < countof(kThreadNames); ++t)
    {
        live.BuildTable([&](auto& b) { return TypesNtd::CreateThreadDescDirect(b, t, kThreadNames[t], 4096, t == kGpu); });
        live.SetUid(QueryEx::ThreadDesc_u24ThreadId, true, t);
        live.PutTable();
        live.SetUid(QueryEx::ThreadIds);
        live.PutArrayU32(t);
    }
    live.SetUid(QueryEx::ThreadIdGpu);
    live.PutU32(kGpu);
}

// One snapshot, as Studio's "Dump in binary format" writes it.
ntd::vector<uint8_t> snapshot(const std::vector<Frame>& frames, float tick_ms)
{
    CaptureContext live(512);
    live.Init();
    bool names_changed = true;
    for (const Frame& frame : frames)
    {
        names_changed = live.StartAddingFrame(names_changed, true);
        live.SelectKV(live.kvframes1_block, live.frames1_block);
        ntd::vector<TypesNtd::ThreadLogDescr> logs;
        for (const Log& log : frame.logs)
        {
            const GPRX::Locator at = GPRX::BuildDataLocator(live.logs1_block.GetBlockId(),
                static_cast<uint32_t>(live.logs1_block.ptr->virtualStartOffset + live.logs1_block.ptr->headerPtr->payload_uncompressed_size));
            live.logs1_block.ptr->AddExternalPayloadChunk(const_cast<uint8_t*>(reinterpret_cast<const uint8_t*>(log.entries.data())), static_cast<mpsize_t>(log.entries.size() * 8));
            logs.emplace_back(log.thread, static_cast<uint32_t>(log.entries.size()), at.entry, false);
        }
        live.BuildTable([&](auto& b) {
            return TypesNtd::CreateFrameDescDirect(b, live.frames_counter, frame.absolute, frame.start, frame.end, frame.start * 100, frame.end * 100, 0, 0, frame.paused, frame.incomplete, &logs);
        });
        live.SetUid(QueryEx::FrameDesc_u24FrameId, true, live.frames_counter);
        live.PutTable();
        live.FinishAddingFrame();
    }
    live.bInitialFillingCompleted = true;
    live.TrimLogs(live.frames_counter, 0);
    live.SelectKV(live.kvlongterm_block, live.longterm_block);
    put_names(live);
    live.SelectKV(live.kvshortterm_block, live.shortterm_block);
    live.SetUid(QueryEx::FrameIdMin);
    live.PutU32(frames.empty() ? 0 : live.frameIdMin);
    live.SetUid(QueryEx::FrameIdMax);
    live.PutU32(frames.empty() ? 0 : live.frameIdMax);
    const TypesNtd::GlobalDesc clock(tick_ms, kGpuTickMs);
    live.SetUid(QueryEx::GlobalDesc);
    live.PutStruct(clock);
    live.SetDataChanged();
    live.CheckExport();
    GPRX::StreamProcessorChunkedMemory out;
    live.live_container->SaveToStream(out, true, true, true);
    return out.GetComposedChunks();
}

void boundary(GPRX::ContainerContext& container, uint32_t id, BlockTypeEx type, uint64_t a, uint64_t b)
{
    container.AddBlock(id, true);
    GPRX::BlockHeader* header = container.GetBlocks().back().headerPtr;
    header->type_id = GPRX::ToBlockType(type);
    header->metadata0 = a;
    header->metadata1 = b;
}

// A data block and the key-value block that points into it.
struct Store
{
    GPRX::ContainerContext& out;
    mpsize_t data, kv;
    Store(GPRX::ContainerContext& c, uint32_t& next, BlockTypeMeta meta, uint32_t frame) : out(c)
    {
        c.AddBlock(next++, true);
        data = GPRX::to_mpsize(c.GetBlocks().size() - 1);
        c.GetBlocks()[data].headerPtr->type_id = GPRX::BlockType::Data;
        c.AddBlock(next++, true);
        kv = GPRX::to_mpsize(c.GetBlocks().size() - 1);
        GPRX::BlockHeader* header = c.GetBlocks()[kv].headerPtr;
        header->type_id = GPRX::BlockType::KVStore;
        header->type_meta = static_cast<uint8_t>(meta);
        if (frame)
            KVStoreEx::PutKvStoreFrameIdToMeta(header, frame);
        c.RebuildDirectLookupTable();
    }
};

// Writes names and the clock of a segment with the same calls as a snapshot does.
struct Writer
{
    GPRX::ContainerContext& out;
    Store& store;
    GPRX::KVStore& kv;
    GPRX::Uid uid = {};
    FbBuilder builder = FbBuilder(1024);
    template <class F> void BuildTable(F make) { builder.Clear(); auto root = make(builder); builder.FinishSizePrefixed(root); }
    template <class... A> void SetUid(QueryEx query, bool compact = false, A... args) { uid.Set(GPRX::ToQuery(query), compact, args...); }
    void PutTable() { GPRX::KVHelper::PutObj(uid, builder.GetBufferPointer(), builder.GetSize(), out, out.GetBlocks()[store.data], &kv); }
    void PutU32(uint32_t v) { kv.Put(uid.entries, uid.size, &uid.precomputed_hash, &v, 1, GPRX::KVStore::SetStrategy::PutOrReplaceSingle); }
    void PutArrayU32(uint32_t v) { kv.Put(uid.entries, uid.size, &uid.precomputed_hash, &v, 1, GPRX::KVStore::SetStrategy::PutToArray); }
};

// A recording in several segments of `size` frames. After segment `gap_after`, frame numbers jump.
ntd::vector<uint8_t> stream(const std::vector<Frame>& frames, uint32_t size, uint32_t gap_after)
{
    GPRX::ContainerContext out;
    uint32_t id = 1, frame_id = 1;
    out.AddBlock(id++, true);
    out.InitMagicBlock(out.GetBlocks().back());
    boundary(out, id++, BlockTypeEx::TrackStart, Enums::AppType::Client, 0);
    for (size_t first = 0, segment = 0; first < frames.size(); first += size, ++segment)
    {
        const size_t last = std::min(frames.size(), first + size) - 1;
        const uint32_t begin = frame_id;
        boundary(out, id++, BlockTypeEx::SegmentStart, (uint64_t{frames[first].absolute} << 32) | begin, frames[first].start);
        for (size_t i = first; i <= last; ++i, ++frame_id)
        {
            const Frame& frame = frames[i];
            out.AddBlock(id++, true);
            out.GetBlocks().back().headerPtr->type_id = GPRX::BlockType::Data;
            ntd::vector<TypesNtd::ThreadLogDescr> logs;
            for (const Log& log : frame.logs)
            {
                const GPRX::Locator at = out.AppendPayloadDataAligned(out.GetBlocks().back(), reinterpret_cast<const uint8_t*>(log.entries.data()), static_cast<mpsize_t>(log.entries.size() * 8));
                logs.emplace_back(log.thread, static_cast<uint32_t>(log.entries.size()), at.entry, false);
            }
            Store store(out, id, BlockTypeMeta::Kv_Frames, frame_id);
            GPRX::KVStore kv(out, &out.GetBlocks()[store.kv]);
            kv.Initialize({8, 0, 32, 16});
            FbBuilder builder;
            builder.FinishSizePrefixed(TypesNtd::CreateFrameDescDirect(builder, frame_id, frame.absolute, frame.start, frame.end, 0, 0, 0, 0, frame.paused, frame.incomplete, &logs));
            GPRX::Uid uid;
            uid.Set(GPRX::ToQuery(QueryEx::FrameDesc_u24FrameId), true, frame_id);
            GPRX::KVHelper::PutObj(uid, builder.GetBufferPointer(), builder.GetSize(), out, out.GetBlocks()[store.data], &kv);
        }
        {
            Store store(out, id, BlockTypeMeta::Kv_LongTerm, 0);
            GPRX::KVStore kv(out, &out.GetBlocks()[store.kv]);
            kv.Initialize({10, 4, 10, 132});
            Writer writer{out, store, kv};
            put_names(writer);
        }
        {
            Store store(out, id, BlockTypeMeta::Kv_ShortTerm, 0);
            GPRX::KVStore kv(out, &out.GetBlocks()[store.kv]);
            kv.Initialize({9, 0, 12, 16});
            Writer writer{out, store, kv};
            writer.SetUid(QueryEx::FrameIdMin);
            writer.PutU32(begin);
            writer.SetUid(QueryEx::FrameIdMax);
            writer.PutU32(frame_id - 1);
            const TypesNtd::GlobalDesc clock(kTickMs, kGpuTickMs);
            writer.SetUid(QueryEx::GlobalDesc);
            GPRX::KVHelper::PutObj(writer.uid, reinterpret_cast<const uint8_t*>(&clock), sizeof(clock), out, out.GetBlocks()[store.data], &kv);
        }
        boundary(out, id++, BlockTypeEx::SegmentFinish, frame_id - 1, frames[last].end);
        if (segment == gap_after)
            frame_id += 5;
    }
    boundary(out, id++, BlockTypeEx::TrackFinish, 0, 0);
    return out.SaveToMemory(true);
}

int main(int argc, char** argv)
{
    if (argc < 2)
        return 2;
    MpInit();
    const auto save = [&](const char* name, const ntd::vector<uint8_t>& bytes) {
        std::ofstream file(std::string(argv[1]) + "/" + name + ".gprx", std::ios::binary);
        file.write(reinterpret_cast<const char*>(bytes.data()), static_cast<std::streamsize>(bytes.size()));
    };
    if (argc > 2) // a large one, to measure with
    {
        save("large", snapshot(make_frames(500, 166000, 1, std::stoi(argv[2]), false), kTickMs));
        return 0;
    }
    save("recorded", BuildCaptureBuffer(256, true)); // from LibMP's own tests: 16 frames of a real client
    save("mixed", snapshot(make_frames(75, 166000, 1, 3, true), kTickMs));
    save("unfocused", snapshot(make_frames(20, 667000, 1, 1, false), kTickMs));
    save("background", snapshot(make_frames(30, 166000, 4, 1, false), kTickMs));
    save("not-drawn", snapshot(make_frames(6, 166000, 0, 1, false), kTickMs));
    save("no-clock", snapshot(make_frames(4, 166000, 1, 1, false), 0.0f));
    save("no-frames", snapshot({}, kTickMs));
    save("segments", stream(make_frames(40, 166000, 1, 2, true), 12, 1));
    return 0;
}
