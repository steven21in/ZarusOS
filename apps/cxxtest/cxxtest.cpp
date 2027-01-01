// cxxtest: C++ exceptions (MinGW g++, SEH unwinding through the OS's Rtl* functions).
#include <cstdio>
#include <stdexcept>
#include <string>
#include <vector>
#include <memory>

static int alive = 0;
struct Guard {
    const char *name;
    Guard(const char *n) : name(n) { alive++; }
    ~Guard() { alive--; }
};

static void deep(int n) {
    Guard g("deep");
    std::vector<std::string> junk(3, "some text to free");
    if (n == 0) throw std::runtime_error("thrown 5 frames down");
    deep(n - 1);
}

struct MyError { int code; };

static int checks = 0, good = 0;
static void check(const char *what, bool ok) {
    checks++;
    if (ok) good++;
    printf("  %-44s %s\n", what, ok ? "ok" : "WRONG");
}

int main() {
    printf("cxxtest: C++ exceptions on Zarus OS\n");
    try { throw 42; } catch (int v) { check("throw int, catch int", v == 42); }
    try { deep(4); } catch (const std::exception &e) {
        check("std::runtime_error caught as std::exception", std::string(e.what()) == "thrown 5 frames down");
    }
    check("destructors ran while unwinding", alive == 0);
    try { throw MyError{7}; } catch (const MyError &e) { check("own type by reference", e.code == 7); }
    try {
        try { throw std::string("inner"); } catch (std::string &s) { s += "+rethrown"; throw; }
    } catch (const std::string &s) { check("rethrow keeps the object", s == "inner+rethrown"); }
    try { throw 1.5; } catch (...) { check("catch (...)", true); }
    try { std::vector<int> v; v.at(3); } catch (const std::out_of_range &) { check("library throws out_of_range", true); }
    int n = 0;
    for (int i = 0; i < 1000; i++) { try { throw i; } catch (int v) { n += v == i; } }
    check("1000 throws in a loop", n == 1000);
    try { auto p = std::make_unique<Guard>("heap"); throw std::logic_error("x"); } catch (std::logic_error &) {}
    check("unique_ptr freed during unwind", alive == 0);
    printf("cxxtest: %d of %d %s\n", good, checks, good == checks ? "all correct" : "FAILED");
    return good == checks ? 0 : 1;
}
