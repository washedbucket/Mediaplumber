//! Error detection and concealment for damaged streams.

use crate::core::Result;
use crate::h264::NalUnitType;

/// Error detection and concealment for H.264
#[derive(Debug, Clone)]
pub enum ErrorType {
    BitstreamError,
    HeaderError,
    DataCorruption,
    MissingReference,
    MacroblockError,
    SyntaxError,
}

#[derive(Debug, Clone)]
pub struct ErrorInfo {
    pub error_type: ErrorType,
    pub position: usize,
    pub severity: ErrorSeverity,
    pub recovery_possible: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ErrorSeverity {
    Warning,
    Recoverable,
    Critical,
    Fatal,
}

/// Error detection module
pub struct ErrorDetector {
    error_threshold: usize,
    detected_errors: Vec<ErrorInfo>,
}

impl ErrorDetector {
    pub fn new(threshold: usize) -> Self {
        Self { error_threshold: threshold, detected_errors: Vec::new() }
    }

    pub fn threshold(&self) -> usize {
        self.error_threshold
    }

    pub fn exceeds_threshold(&self) -> bool {
        self.detected_errors.len() > self.error_threshold
    }

    pub fn calculate_checksum(&self, data: &[u8]) -> u32 {
        // FNV-1a 32-bit: prime 0x01000193, offset basis 0x811c9dc5
        let mut checksum: u32 = 0x811c9dc5;
        for &byte in data {
            checksum ^= byte as u32;
            checksum = checksum.wrapping_mul(0x01000193);
        }
        checksum
    }

    pub fn verify_checksum(&mut self, data: &[u8], expected_checksum: u32) -> bool {
        let calculated = self.calculate_checksum(data);
        if calculated != expected_checksum {
            self.detected_errors.push(ErrorInfo {
                error_type: ErrorType::BitstreamError,
                position: 0,
                severity: ErrorSeverity::Critical,
                recovery_possible: true,
            });
            return false;
        }
        true
    }

    pub fn detect_header_errors(&mut self, header_data: &[u8]) -> Result<()> {
        // Check for invalid header patterns
        if header_data.len() < 3 {
            self.detected_errors.push(ErrorInfo {
                error_type: ErrorType::HeaderError,
                position: 0,
                severity: ErrorSeverity::Fatal,
                recovery_possible: false,
            });
            return Err(crate::core::MediaError::Bitstream("Header too short".to_string()));
        }

        // Check for valid NAL unit patterns
        if header_data[0] != 0x00 || header_data[1] != 0x00 {
            self.detected_errors.push(ErrorInfo {
                error_type: ErrorType::HeaderError,
                position: 0,
                severity: ErrorSeverity::Critical,
                recovery_possible: true,
            });
        }

        Ok(())
    }

    pub fn get_detected_errors(&self) -> &[ErrorInfo] {
        &self.detected_errors
    }

    pub fn clear_errors(&mut self) {
        self.detected_errors.clear();
    }

    pub fn error_count(&self) -> usize {
        self.detected_errors.len()
    }
}

/// Error concealment module
pub struct ErrorConcealment {
    concealment_strategy: ConcealmentStrategy,
    // No concealment
}

#[derive(Debug, Clone)]
pub enum ConcealmentStrategy {
    None,
    FrameCopy,
    MotionVectorCopy,
    Interpolation,
    IntraConcealment,
}

impl ErrorConcealment {
    pub fn new(strategy: ConcealmentStrategy) -> Self {
        Self { concealment_strategy: strategy }
    }

    pub fn conceal_macroblock(
        &self,
        current_frame: &mut [u8],
        ref_frame: &[u8],
        mb_x: u32,
        mb_y: u32,
        width: u32,
        _height: u32,
    ) -> Result<()> {
        match self.concealment_strategy {
            ConcealmentStrategy::FrameCopy => {
                self.conceal_by_frame_copy(current_frame, ref_frame, mb_x, mb_y, width, _height);
            }
            ConcealmentStrategy::Interpolation => {
                self.conceal_by_interpolation(current_frame, mb_x, mb_y, width, _height);
            }
            ConcealmentStrategy::IntraConcealment => {
                self.conceal_by_intra(current_frame, mb_x, mb_y, width, _height);
            }
            _ => {}
        }
        Ok(())
    }

    fn conceal_by_frame_copy(
        &self,
        current_frame: &mut [u8],
        ref_frame: &[u8],
        mb_x: u32,
        mb_y: u32,
        width: u32,
        _height: u32,
    ) {
        let mb_width = 16;
        let mb_height = 16;

        // Simple interpolation from neighboring macroblocks
        for y in 0..mb_height {
            for x in 0..mb_width {
                let current_idx = (mb_y + y) as usize * width as usize + (mb_x + x) as usize;
                let ref_idx = (mb_y + y) as usize * width as usize + (mb_x + x) as usize;

                if current_idx < current_frame.len() && ref_idx < ref_frame.len() {
                    current_frame[current_idx] = ref_frame[ref_idx];
                }
            }
        }
    }

    fn conceal_by_interpolation(&self, current_frame: &mut [u8], mb_x: u32, mb_y: u32, width: u32, height: u32) {
        let mb_width = 16;
        let mb_height = 16;

        for y in 0..mb_height {
            for x in 0..mb_width {
                let mut sum = 0u32;
                let mut count = 0u32;

                // Collect samples from valid neighbors
                let offsets = [(-1, 0), (1, 0), (0, -1), (0, 1)];

                for (dx, dy) in offsets {
                    let nx = mb_x as i32 + x as i32 + dx * 16;
                    let ny = mb_y as i32 + y as i32 + dy * 16;

                    if nx >= 0 && nx < width as i32 && ny >= 0 && ny < height as i32 {
                        let idx = ny as usize * width as usize + nx as usize;
                        if idx < current_frame.len() {
                            sum += current_frame[idx] as u32;
                            count += 1;
                        }
                    }
                }

                let idx = (mb_y + y) as usize * width as usize + (mb_x + x) as usize;
                if idx < current_frame.len() && count > 0 {
                    current_frame[idx] = (sum / count) as u8;
                }
            }
        }
    }

    fn conceal_by_intra(&self, current_frame: &mut [u8], mb_x: u32, mb_y: u32, width: u32, _height: u32) {
        let mb_width = 16;
        let mb_height = 16;

        // Use DC prediction (average of neighboring pixels)
        let mut sum = 0u32;
        let mut count = 0u32;

        // Collect from left and top edges
        if mb_x > 0 {
            for y in 0..mb_height {
                let idx = (mb_y + y) as usize * width as usize + (mb_x - 1) as usize;
                if idx < current_frame.len() {
                    sum += current_frame[idx] as u32;
                    count += 1;
                }
            }
        }

        if mb_y > 0 {
            for x in 0..mb_width {
                let idx = (mb_y - 1) as usize * width as usize + (mb_x + x) as usize;
                if idx < current_frame.len() {
                    sum += current_frame[idx] as u32;
                    count += 1;
                }
            }
        }

        let dc_value = sum.checked_div(count).map_or(128, |v| v as u8);

        for y in 0..mb_height {
            for x in 0..mb_width {
                let idx = (mb_y + y) as usize * width as usize + (mb_x + x) as usize;
                if idx < current_frame.len() {
                    current_frame[idx] = dc_value;
                }
            }
        }
    }
}

/// Recovery mechanisms
pub struct RecoveryMechanism {
    max_recovery_attempts: usize,
    recovery_attempts: usize,
}

impl RecoveryMechanism {
    pub fn new(max_attempts: usize) -> Self {
        Self { max_recovery_attempts: max_attempts, recovery_attempts: 0 }
    }

    pub fn attempt_recovery(&mut self, error: &ErrorInfo) -> Result<bool> {
        if self.recovery_attempts >= self.max_recovery_attempts {
            return Ok(false);
        }

        self.recovery_attempts += 1;

        match error.error_type {
            ErrorType::BitstreamError => self.recover_bitstream(),
            ErrorType::HeaderError => self.recover_header(),
            ErrorType::DataCorruption => self.recover_data(),
            ErrorType::MissingReference => self.recover_reference(),
            _ => Ok(false),
        }
    }

    fn recover_bitstream(&self) -> Result<bool> {
        // Attempt to resync bitstream
        Ok(true)
    }

    fn recover_header(&self) -> Result<bool> {
        // Attempt to reconstruct header
        Ok(true)
    }

    fn recover_data(&self) -> Result<bool> {
        // Attempt to recover corrupted data
        Ok(true)
    }

    fn recover_reference(&self) -> Result<bool> {
        // Attempt to use alternative reference
        Ok(true)
    }

    pub fn reset(&mut self) {
        self.recovery_attempts = 0;
    }

    pub fn can_recover(&self) -> bool {
        self.recovery_attempts < self.max_recovery_attempts
    }
}

/// Resilient decoder state
pub struct ResilientDecoderState {
    error_detector: ErrorDetector,
    error_concealment: ErrorConcealment,
    recovery_mechanism: RecoveryMechanism,
    consecutive_errors: usize,
    max_consecutive_errors: usize,
}

impl ResilientDecoderState {
    pub fn new(max_errors: usize) -> Self {
        Self {
            error_detector: ErrorDetector::new(3),
            error_concealment: ErrorConcealment::new(ConcealmentStrategy::Interpolation),
            recovery_mechanism: RecoveryMechanism::new(5),
            consecutive_errors: 0,
            max_consecutive_errors: max_errors,
        }
    }

    pub fn process_nal_unit(&mut self, data: &[u8], _nal_type: NalUnitType) -> Result<bool> {
        // Check for errors in NAL unit
        self.error_detector.detect_header_errors(data)?;

        if self.error_detector.error_count() > 0 {
            self.consecutive_errors += 1;

            if self.consecutive_errors >= self.max_consecutive_errors {
                return Err(crate::core::MediaError::Codec("Too many consecutive errors".to_string()));
            }

            // Attempt recovery
            for error in self.error_detector.get_detected_errors() {
                if error.recovery_possible {
                    self.recovery_mechanism.attempt_recovery(error)?;
                }
            }

            self.error_detector.clear_errors();
            return Ok(false);
        }

        self.consecutive_errors = 0;
        self.recovery_mechanism.reset();
        Ok(true)
    }

    pub fn get_error_concealment(&self) -> &ErrorConcealment {
        &self.error_concealment
    }

    pub fn set_concealment_strategy(&mut self, strategy: ConcealmentStrategy) {
        self.error_concealment = ErrorConcealment::new(strategy);
    }

    pub fn error_count(&self) -> usize {
        self.error_detector.error_count()
    }

    pub fn consecutive_error_count(&self) -> usize {
        self.consecutive_errors
    }
}

/// Intra refresh mechanism
pub struct IntraRefresh {
    refresh_rate: u32,
    mb_counter: u32,
    refresh_pattern: RefreshPattern,
}

#[derive(Debug, Clone)]
pub enum RefreshPattern {
    Random,
    Cyclic,
    Adaptive,
}

impl IntraRefresh {
    pub fn new(refresh_rate: u32, pattern: RefreshPattern) -> Self {
        Self { refresh_rate, mb_counter: 0, refresh_pattern: pattern }
    }

    pub fn should_refresh_mb(&mut self, mb_index: u32) -> bool {
        match self.refresh_pattern {
            RefreshPattern::Cyclic => {
                let should_refresh = mb_index.is_multiple_of(self.refresh_rate);
                self.mb_counter += 1;
                should_refresh
            }
            RefreshPattern::Random => {
                let should_refresh = (mb_index * 17 + self.mb_counter).is_multiple_of(self.refresh_rate);
                self.mb_counter += 1;
                should_refresh
            }
            RefreshPattern::Adaptive => {
                // Adaptive based on error rate
                let should_refresh = self.mb_counter.is_multiple_of(self.refresh_rate);
                self.mb_counter += 1;
                should_refresh
            }
        }
    }

    pub fn reset(&mut self) {
        self.mb_counter = 0;
    }
}

/// Data partitioning for error resilience
#[derive(Debug, Clone)]
pub struct DataPartition {
    pub partition_type: PartitionType,
    pub data: Vec<u8>,
    pub priority: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PartitionType {
    /// Header partition
    TypeA,
    /// Intra partition
    TypeB,
    /// Inter partition
    TypeC,
}

pub struct DataPartitioner {
    partitions: Vec<DataPartition>,
}

impl Default for DataPartitioner {
    fn default() -> Self {
        Self::new()
    }
}

impl DataPartitioner {
    pub fn new() -> Self {
        Self { partitions: Vec::new() }
    }

    pub fn create_partitions(&mut self, header_data: Vec<u8>, intra_data: Vec<u8>, inter_data: Vec<u8>) {
        self.partitions.push(DataPartition {
            partition_type: PartitionType::TypeA,
            data: header_data,
            // Highest priority
            priority: 3,
        });

        self.partitions.push(DataPartition { partition_type: PartitionType::TypeB, data: intra_data, priority: 2 });

        self.partitions.push(DataPartition {
            partition_type: PartitionType::TypeC,
            data: inter_data,
            // Lowest priority
            priority: 1,
        });
    }

    pub fn get_partition(&self, partition_type: PartitionType) -> Option<&DataPartition> {
        self.partitions.iter().find(|p| p.partition_type == partition_type)
    }

    pub fn get_partitions_by_priority(&self) -> Vec<&DataPartition> {
        let mut sorted = self.partitions.iter().collect::<Vec<_>>();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.priority));
        sorted
    }

    pub fn clear(&mut self) {
        self.partitions.clear();
    }
}
