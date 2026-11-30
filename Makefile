CXX ?= c++
CPPFLAGS += -Isrc -Ithird_party/json11
CXXFLAGS ?= -O2 -DNDEBUG
CXXFLAGS += -std=c++17 -Wall -Wextra -Wpedantic -Werror -pthread -fstack-protector-strong
LDFLAGS += -pthread -Wl,-z,relro,-z,now
BUILD_DIR ?= build

COMMON = src/common.cpp third_party/json11/json11.cpp
SOURCES = src/main.cpp src/runtime.cpp src/configure.cpp src/gateway.cpp $(COMMON)
OBJECTS = $(patsubst %.cpp,$(BUILD_DIR)/%.o,$(SOURCES))

.PHONY: all clean test test-cpp test-python
all: $(BUILD_DIR)/cloudsync-native

$(BUILD_DIR)/cloudsync-native: $(OBJECTS)
	$(CXX) $^ $(LDFLAGS) -o $@

$(BUILD_DIR)/%.o: %.cpp Makefile
	@mkdir -p $(dir $@)
	$(CXX) $(CPPFLAGS) $(CXXFLAGS) -MMD -MP -c $< -o $@

$(BUILD_DIR)/test-configure: tests/test_configure.cpp src/configure.cpp $(COMMON)
	@mkdir -p $(dir $@)
	$(CXX) $(CPPFLAGS) $(CXXFLAGS) $^ $(LDFLAGS) -o $@

$(BUILD_DIR)/test-common: tests/test_common.cpp $(COMMON)
	@mkdir -p $(dir $@)
	$(CXX) $(CPPFLAGS) $(CXXFLAGS) $^ $(LDFLAGS) -o $@

$(BUILD_DIR)/test-gateway: tests/test_gateway.cpp $(COMMON) src/gateway.cpp
	@mkdir -p $(dir $@)
	$(CXX) $(CPPFLAGS) $(CXXFLAGS) -DCLOUDSYNC_GATEWAY_TEST tests/test_gateway.cpp $(COMMON) $(LDFLAGS) -o $@

test-cpp: $(BUILD_DIR)/test-configure $(BUILD_DIR)/test-common $(BUILD_DIR)/test-gateway
	$(BUILD_DIR)/test-configure
	$(BUILD_DIR)/test-common
	$(BUILD_DIR)/test-gateway

test-python: $(BUILD_DIR)/test-gateway
	CLOUDSYNC_GATEWAY_TEST_BINARY=$(abspath $(BUILD_DIR)/test-gateway) python3 -m unittest discover -s tests -p 'test_*.py' -v

test: all test-cpp test-python

clean:
	rm -rf $(BUILD_DIR)

-include $(OBJECTS:.o=.d)
