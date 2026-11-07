//! Экран и ввод (`Screen`), вывод звука (`AudioOutput`) и сеть (`Network`): одна команда
//! IR на вызов.

use intermediate_representation::{
    AudioRequest, Constant, IntegerType, IrType, NetworkRequest, Operation, ScreenRequest, ValueId,
};
use syntax_tree::{Argument, Expression};

use crate::lowerer::{FunctionState, Lowerer, LoweringResult, unsupported};

impl Lowerer<'_> {
    /// `Screen.Open(width, height, title)`, `Screen.Show(texture)`, вопросы о клавишах и мыши,
    /// `Screen.Close()`.
    pub(crate) fn lower_screen_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        // Набранный текст: служба отдаёт его на миг (до следующего кадра), и он сразу
        // копируется в регион вызывающего той же командой, что и `Concatenate`.
        if name == "TypedText" {
            let ([frame], IrType::Enum(result)) = (arguments, &result_type) else {
                return unsupported(expression.span, "`Screen.TypedText` without a region");
            };
            let region = self.lower_expression(state, &frame.value)?;
            let typed = self.append(
                state,
                Operation::Screen {
                    request: ScreenRequest::TypedText,
                    arguments: Vec::new(),
                    result: None,
                },
                IrType::Text,
            );
            let nothing = self.constant(state, Constant::Text(String::new()), IrType::Text);
            let result = *result;
            return Ok(self.append(
                state,
                Operation::TextConcatenate {
                    region,
                    first: typed,
                    second: nothing,
                    result,
                },
                result_type,
            ));
        }
        let request = match name {
            "Open" => ScreenRequest::Open,
            "Show" => ScreenRequest::Show,
            "IsOpen" => ScreenRequest::IsOpen,
            "IsInBackground" => ScreenRequest::IsInBackground,
            "IsKeyDown" => ScreenRequest::IsKeyDown,
            "WasKeyPressed" => ScreenRequest::WasKeyPressed,
            "MouseX" => ScreenRequest::MouseX,
            "MouseY" => ScreenRequest::MouseY,
            "MouseWheel" => ScreenRequest::MouseWheel,
            "MouseMovementX" => ScreenRequest::MouseMovementX,
            "MouseMovementY" => ScreenRequest::MouseMovementY,
            "MouseCapture" => ScreenRequest::CaptureMouse,
            "Close" => ScreenRequest::Close,
            _ => return unsupported(expression.span, format!("`Screen.{name}`")),
        };
        let mut values = Vec::new();
        for argument in arguments {
            values.push(self.lower_expression(state, &argument.value)?);
        }
        let values = match (request, values.as_slice()) {
            // Текстура — структура `{ регион, ширина, высота, точки, уровни, sRGB }`
            // (`gpu_texture_layout`): показу нужны точки уровня 0, размеры и гамма.
            (ScreenRequest::Show, [texture]) => {
                let uint32 = IrType::Integer(IntegerType::UINT32);
                let fields = [
                    (3, IrType::Array(Box::new(uint32.clone()))),
                    (1, uint32.clone()),
                    (2, uint32),
                    (5, IrType::Boolean),
                ];
                fields
                    .into_iter()
                    .map(|(field, field_type)| {
                        self.append(
                            state,
                            Operation::ExtractField {
                                value: *texture,
                                field,
                            },
                            field_type,
                        )
                    })
                    .collect()
            }
            // Клавиша — номер варианта `Key`.
            (ScreenRequest::IsKeyDown | ScreenRequest::WasKeyPressed, [key]) => {
                vec![self.append(
                    state,
                    Operation::VariantTag { value: *key },
                    IrType::Integer(IntegerType::TAG),
                )]
            }
            _ => values,
        };
        let result = match &result_type {
            IrType::Enum(layout) => Some(*layout),
            _ => None,
        };
        Ok(self.append(
            state,
            Operation::Screen {
                request,
                arguments: values,
                result,
            },
            result_type,
        ))
    }

    /// `AudioOutput.Open(sampleRate)`, `FramesWanted()`, `Write(samples)`, `IsOpen()`,
    /// `Close()`.
    pub(crate) fn lower_audio_output_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let request = match name {
            "Open" => AudioRequest::Open,
            "FramesWanted" => AudioRequest::FramesWanted,
            "Write" => AudioRequest::Write,
            "IsOpen" => AudioRequest::IsOpen,
            "Close" => AudioRequest::Close,
            _ => return unsupported(expression.span, format!("`AudioOutput.{name}`")),
        };
        let mut values = Vec::new();
        for argument in arguments {
            values.push(self.lower_expression(state, &argument.value)?);
        }
        let result = match &result_type {
            IrType::Enum(layout) => Some(*layout),
            _ => None,
        };
        Ok(self.append(
            state,
            Operation::Audio {
                request,
                arguments: values,
                result,
            },
            result_type,
        ))
    }

    /// `Network.UdpOpen(port)`, `UdpPort`, `UdpSend`, `UdpReceive`, `UdpSender`, `UdpClose`,
    /// `Resolve`, `ResolvedAddress`.
    pub(crate) fn lower_network_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let request = match name {
            "UdpOpen" => NetworkRequest::UdpOpen,
            "UdpPort" => NetworkRequest::UdpPort,
            "UdpSend" => NetworkRequest::UdpSend,
            "UdpReceive" => NetworkRequest::UdpReceive,
            "UdpSender" => NetworkRequest::UdpSender,
            "UdpClose" => NetworkRequest::UdpClose,
            "Resolve" => NetworkRequest::Resolve,
            "ResolvedAddress" => NetworkRequest::ResolvedAddress,
            "TcpListen" => NetworkRequest::TcpListen,
            "TcpAccept" => NetworkRequest::TcpAccept,
            "TcpConnect" => NetworkRequest::TcpConnect,
            "TcpState" => NetworkRequest::TcpState,
            "TcpSend" => NetworkRequest::TcpSend,
            "TcpReceive" => NetworkRequest::TcpReceive,
            "TcpPort" => NetworkRequest::TcpPort,
            "TcpPeer" => NetworkRequest::TcpPeer,
            "TcpClose" => NetworkRequest::TcpClose,
            _ => return unsupported(expression.span, format!("`Network.{name}`")),
        };
        let mut values = Vec::new();
        for argument in arguments {
            values.push(self.lower_expression(state, &argument.value)?);
        }
        Ok(self.append(
            state,
            Operation::Network {
                request,
                arguments: values,
            },
            result_type,
        ))
    }

    /// `Gamepad.IsConnected(player)`, кнопки, стики (две оси → вектор), курки, вибрация.
    pub(crate) fn lower_gamepad_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let mut values = Vec::new();
        for argument in arguments {
            values.push(self.lower_expression(state, &argument.value)?);
        }
        let uint32 = IrType::Integer(IntegerType::UINT32);
        let screen = |request: ScreenRequest, arguments: Vec<ValueId>| Operation::Screen {
            request,
            arguments,
            result: None,
        };
        match (name, values.as_slice()) {
            ("IsConnected", [player]) => Ok(self.append(
                state,
                screen(ScreenRequest::GamepadConnected, vec![*player]),
                result_type,
            )),
            ("IsButtonDown" | "WasButtonPressed", [player, button]) => {
                let tag = self.append(
                    state,
                    Operation::VariantTag { value: *button },
                    IrType::Integer(IntegerType::TAG),
                );
                let request = if name == "IsButtonDown" {
                    ScreenRequest::GamepadButtonDown
                } else {
                    ScreenRequest::GamepadButtonPressed
                };
                Ok(self.append(state, screen(request, vec![*player, tag]), result_type))
            }
            ("StickLeft" | "StickRight" | "TriggerLeft" | "TriggerRight", [player]) => {
                let axes: &[i128] = match name {
                    "StickLeft" => &[0, 1],
                    "StickRight" => &[2, 3],
                    "TriggerLeft" => &[4],
                    _ => &[5],
                };
                let mut lanes = Vec::new();
                for axis in axes {
                    let axis = self.constant(state, Constant::Integer(*axis), uint32.clone());
                    lanes.push(self.append(
                        state,
                        screen(ScreenRequest::GamepadAxis, vec![*player, axis]),
                        IrType::Float32,
                    ));
                }
                if lanes.len() == 1 {
                    return Ok(lanes[0]);
                }
                Ok(self.append(state, Operation::MakeVector { lanes }, result_type))
            }
            ("Vibrate", [player, low, high]) => Ok(self.append(
                state,
                screen(ScreenRequest::GamepadVibrate, vec![*player, *low, *high]),
                result_type,
            )),
            _ => unsupported(expression.span, format!("`Gamepad.{name}`")),
        }
    }
}
