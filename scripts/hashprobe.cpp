// Validation probe for crates/airsane-escl/src/uuid.rs.
//
// airsane-escl has to reproduce the UUID that libstdc++'s std::hash<std::string>
// produces inside AirSane's Uuid::initFromString -- on whatever the build box is
// (the target is 32-bit armv7, so size_t is 4 bytes and GCC 9 uses _Hash_bytes,
// not the 64-bit MurmurHash3 x64_128). Build and run this there; the printed
// hash table and UUIDs are the ground truth the Rust tests are derived from:
//
//   g++ -O0 -o /tmp/hashprobe scripts/hashprobe.cpp && /tmp/hashprobe
//
#include <cstring>
#include <fstream>
#include <functional>
#include <iomanip>
#include <iostream>
#include <sstream>
#include <string>

static std::string
machineId()
{
  std::string id;
  std::getline(std::ifstream("/etc/machine-id"), id);
  return id;
}

// Uuid::initFromString from AirSane's basic/uuid.cpp, verbatim except for the
// 16-byte buffer and the printing.
static std::string
uuidOf(const std::string& name)
{
  auto hashfn = std::hash<std::string>();
  std::string s = machineId() + name;
  union
  {
    size_t h;
    char c[sizeof(h)];
  } hash;
  size_t pos = 0;
  while (pos < s.length()) {
    hash.h = hashfn(s);
    for (size_t i = 0; i < sizeof(hash) && pos + i < s.length(); ++i)
      s[pos + i] ^= hash.c[i];
    pos += sizeof(hash);
  }
  while (s.length() < 16) {
    hash.h = hashfn(s);
    s += std::string(hash.c, sizeof(hash));
  }
  unsigned char data[16];
  std::memset(data, 0, sizeof(data));
  for (size_t i = 0; i < s.length(); ++i)
    data[i % sizeof(data)] ^= (unsigned char)s[i];
  data[6] &= 0x0f;
  data[6] |= 0x50;
  data[8] &= 0x3f;
  data[8] |= 0x80;

  std::ostringstream os;
  os << std::hex << std::noshowbase;
  for (size_t i = 0; i < sizeof(data); ++i) {
    if (i == 4 || i == 6 || i == 8 || i == 10)
      os << "-";
    os << (data[i] >> 4 & 0xf) << (data[i] & 0xf);
  }
  return os.str();
}

int
main()
{
  std::cout << "sizeof(size_t)=" << sizeof(size_t) << "\n";
  std::cout << "machine_id=" << machineId() << "\n\n";

  std::cout << "== hashes: <length>\\t<decimal hash>\\t<string>\n";
  std::hash<std::string> h;
  std::string s;
  for (int len = 0; len <= 40; ++len) {
    if (len)
      s.push_back(char('a' + (len * 7 + 3) % 26));
    std::cout << len << "\t" << h(s) << "\t" << s << "\n";
  }

  std::cout << "\n== uuid candidates (compare against the live scan:UUID)\n";
  for (const char* name : { "epsonscan2:EPSON L3210 Series:003:002:1",
                            "epsonscan2:EPSON L3210 Series:003:002:0",
                            "epsonscan2:EPSON L3210 Series:1",
                            "epsonscan2:EPSON L3210 Series" })
    std::cout << uuidOf(name) << "\t" << name << "\n";
  return 0;
}
